//! Build-output garbage collection against real tools: what a build
//! collects on its own, what `cabin clean --gc` collects, and how both
//! cooperate with a process using the build directory.

use std::io::{BufRead, BufReader, Read as _};
use std::process::Stdio;

use cabin_build::gc::BuildDirLock;

use super::*;

fn cabin_in(dir: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    cabin_with_config()
        .args(args)
        .arg("--manifest-path")
        .arg(dir.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.join("build"))
        .assert()
}

/// A C++ program calling into C, both built from `sources`.
fn write_project(dir: &Path, cxx: &str, c: &str) {
    write(
        dir,
        "cabin.toml",
        &format!(
            r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/{cxx}", "src/{c}"]
"#
        ),
    );
    write(
        dir,
        &format!("src/{cxx}"),
        r#"#include <cstdio>
extern "C" int helper(void);
int main() {
  std::puts("demo-ran");
  return helper();
}
"#,
    );
    write(dir, &format!("src/{c}"), "int helper(void) { return 0; }\n");
}

/// Build, then rename both sources so their objects leave the plan.
fn build_then_rename(dir: &Path) {
    write_project(dir, "main.cc", "helper.c");
    cabin_in(dir, &["build"]).success();
    fs::remove_file(dir.join("src/main.cc")).unwrap();
    fs::remove_file(dir.join("src/helper.c")).unwrap();
    write_project(dir, "app.cc", "util.c");
}

fn object(dir: &Path, source: &str) -> PathBuf {
    dir.join("build/dev/packages/demo/obj/demo/src")
        .join(format!("{source}.{}", host_obj_ext()))
}

/// Advance the build directory's clock by `days` active days on which
/// nothing was used, as if other projects' builds had shared it.
pub(super) fn pass_active_days(dir: &Path, days: u64) {
    let today = cabin_build::gc::today();
    for day in 1..=days {
        cabin_build::gc::record_use(
            &dir.join("build"),
            std::iter::empty::<&camino::Utf8Path>(),
            today + day,
        )
        .unwrap();
    }
}

#[test]
fn build_collects_outputs_unused_for_over_max_age() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    build_then_rename(dir);
    write(dir, "build/notes.txt", "mine");

    pass_active_days(dir, 30);
    cabin_in(dir, &["build"]).success();
    assert!(
        object(dir, "main.cc").exists() && object(dir, "helper.c").exists(),
        "30 active days is not over the default max-age"
    );

    pass_active_days(dir, 1);
    cabin_in(dir, &["build"])
        .success()
        .stderr(predicate::str::contains("unused for over 30 active days"));
    assert!(!object(dir, "main.cc").exists());
    assert!(!object(dir, "helper.c").exists());
    assert!(object(dir, "app.cc").exists() && object(dir, "util.c").exists());
    assert!(dir.join("build/notes.txt").exists(), "untracked files stay");

    // A build with nothing to do still uses its outputs.
    pass_active_days(dir, 31);
    cabin_in(dir, &["build"]).success();
    assert!(object(dir, "app.cc").exists() && object(dir, "util.c").exists());

    cabin_in(dir, &["-v", "build"])
        .success()
        .stderr(predicate::str::contains("ninja: no work to do."));
}

#[test]
fn a_build_dir_spelled_with_dot_dot_is_collected() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("sub")).unwrap();
    let build = || {
        cabin_with_config()
            .args(["build", "--manifest-path"])
            .arg(dir.join("cabin.toml"))
            .arg("--build-dir")
            .arg(dir.join("sub/../build"))
            .assert()
            .success();
    };
    write_project(dir, "main.cc", "helper.c");
    build();
    fs::remove_file(dir.join("src/main.cc")).unwrap();
    fs::remove_file(dir.join("src/helper.c")).unwrap();
    write_project(dir, "app.cc", "util.c");
    pass_active_days(dir, 31);
    build();
    assert!(!object(dir, "main.cc").exists());
    assert!(object(dir, "app.cc").exists());
}

#[test]
fn auto_false_leaves_collection_to_clean_gc() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(dir, ".cabin/config.toml", "[gc]\nauto = false\n");
    build_then_rename(dir);
    // cl uses /showIncludes, so its planned .obj.d paths can hold user files.
    let untracked = ["main.cc", "helper.c"].map(|src| object(dir, src).with_extension("obj.d"));
    for path in &untracked {
        fs::write(path, "mine").unwrap();
    }
    pass_active_days(dir, 31);

    cabin_in(dir, &["build"]).success();
    assert!(object(dir, "main.cc").exists());

    let before = dir_files(&dir.join("build"));
    let quiet = cabin_in(dir, &["clean", "--gc", "--dry-run", "--quiet"])
        .success()
        .stderr("");
    cabin_in(dir, &["clean", "--gc", "--dry-run"])
        .success()
        .stdout(quiet.get_output().stdout.clone())
        .stderr(predicate::str::contains("(dry-run"))
        .stdout(predicate::str::contains(host_path("src/main.cc.")))
        .stdout(predicate::str::contains(host_path("src/helper.c.")))
        .stdout(predicate::str::contains(host_path("src/main.cc.obj.d")).not())
        .stdout(predicate::str::contains(host_path("src/helper.c.obj.d")).not());
    assert_eq!(
        dir_files(&dir.join("build")),
        before,
        "dry-run changes nothing"
    );

    cabin_in(dir, &["clean", "--gc"]).success();
    for path in untracked {
        assert_eq!(fs::read_to_string(path).unwrap(), "mine");
    }
    let mut removed: Vec<_> = before
        .difference(&dir_files(&dir.join("build")))
        .cloned()
        .collect();
    removed.retain(|path| path.extension().is_some_and(|ext| ext == host_obj_ext()));
    assert_eq!(
        removed,
        [object(dir, "helper.c"), object(dir, "main.cc")],
        "the real run removes the objects the dry run listed"
    );
}

/// Each path takes one line, whatever its name holds, and a list that
/// nobody gets is an error.
#[cfg(unix)]
#[test]
fn a_dry_run_lists_every_path_or_fails() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = &tmp.path().join("a\u{1b}[2Jb");
    build_then_rename(dir);
    pass_active_days(dir, 31);
    let before = dir_files(dir);
    for gc in [true, false] {
        let mut args = vec!["clean", "--dry-run"];
        args.extend(gc.then_some("--gc"));
        let listed = cabin_in(dir, &args).success();
        let listed = String::from_utf8_lossy(&listed.get_output().stdout).into_owned();
        let paths: std::collections::BTreeSet<&str> = listed.lines().collect();
        assert!(paths.len() > 1, "{listed}");
        assert_eq!(paths.len(), listed.lines().count(), "{listed}");
        assert!(listed.lines().all(|line| line.contains("[2Jb")), "{listed}");
        // A depfile that Ninja does not read stays beside its object.
        let stays = |name: &&str| before.iter().any(|path| path.ends_with(&name[1..]));
        let depfiles = ["/main.cc.o.d", "/helper.c.o.d"].into_iter().filter(stays);
        for output in ["/main.cc.o", "/helper.c.o", "/demo/demo"]
            .into_iter()
            .chain(depfiles)
        {
            // A path ends its line or a blank follows it.
            let named = listed.lines().any(|line| {
                let (_, below) = line.rsplit_once("[2Jb").unwrap();
                below
                    .rsplit_once(output)
                    .is_some_and(|(_, rest)| rest.is_empty() || rest.starts_with(' '))
            });
            assert_eq!(named, gc, "{output}: {listed}");
        }
        assert!(!listed.contains('\u{1b}'), "{listed}");

        let failed = std_command(&cabin())
            .args(&args)
            .args(["--manifest-path", "cabin.toml"])
            .current_dir(dir)
            .stdout(super::distribution_artifacts::closed_pipe())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("error"), "{args:?}: {stderr}");
    }
    assert_eq!(dir_files(dir), before);
}

#[test]
fn clean_gc_flags_override_the_policy() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    build_then_rename(dir);
    pass_active_days(dir, 3);
    // The rebuild marks the renamed sources' objects used today; the
    // old objects were last used three active days ago.
    cabin_in(dir, &["build"]).success();

    cabin_in(dir, &["clean", "--gc", "--max-age", "3"]).success();
    assert!(object(dir, "main.cc").exists());
    cabin_in(dir, &["clean", "--gc", "--max-age", "2"]).success();
    assert!(!object(dir, "main.cc").exists());

    // Recently used outputs survive any size budget, with a warning.
    cabin_in(dir, &["clean", "--gc", "--max-size", "0"])
        .success()
        .stderr(predicate::str::contains("more than the 0 B size budget"));
    assert!(object(dir, "app.cc").exists());
}

/// Reads through the line that says that Cabin waits for a lock.  A
/// warning may come first.
fn read_until_blocking(stderr: &mut impl BufRead) -> String {
    let mut read = String::new();
    while !read.contains("Blocking") {
        assert_ne!(stderr.read_line(&mut read).unwrap(), 0, "{read}");
    }
    read
}

#[test]
fn collection_waits_for_processes_using_the_build_dir() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    build_then_rename(dir);
    pass_active_days(dir, 31);

    // Stands in for a `cabin run` or `cabin test` still using outputs.
    let lock = BuildDirLock::shared(&dir.join("build"), || {}).unwrap();
    cabin_in(dir, &["build", "-v"])
        .success()
        .stderr(predicate::str::contains("in use by another process"));
    assert!(object(dir, "main.cc").exists());

    let mut clean = spawn_cabin(dir, &["clean", "--gc"]);
    let mut stderr = BufReader::new(clean.stderr.take().unwrap());
    let mut line = read_until_blocking(&mut stderr);
    assert!(object(dir, "main.cc").exists());

    drop(lock);
    stderr.read_to_string(&mut line).unwrap();
    assert!(clean.wait().unwrap().success(), "{line}");
    assert!(!object(dir, "main.cc").exists());
}

#[test]
fn builds_of_one_profile_tree_take_turns() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    build_then_rename(dir);
    let ninja = dir.join("build/dev/build.ninja");
    let written = fs::read(&ninja).unwrap();
    // Stands in for a build running Ninja in the `dev` tree.
    let tree = BuildDirLock::exclusive(&dir.join("build/dev"), || {}).unwrap();
    // The `release` tree is its own.
    cabin()
        .args(["build", "--release", "--manifest-path"])
        .arg(dir.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.join("build"))
        .timeout(std::time::Duration::from_secs(300))
        .assert()
        .success();

    let mut build = spawn_cabin(dir, &["build"]);
    let mut stderr = BufReader::new(build.stderr.take().unwrap());
    let mut line = read_until_blocking(&mut stderr);
    assert_eq!(fs::read(&ninja).unwrap(), written);

    drop(tree);
    stderr.read_to_string(&mut line).unwrap();
    assert!(build.wait().unwrap().success(), "{line}");
    assert_ne!(fs::read(&ninja).unwrap(), written);
    assert!(object(dir, "app.cc").is_file());

    // Beside a shared holder, only a build that asks for the lock
    // exclusively waits.
    let tree = BuildDirLock::shared(&dir.join("build/dev"), || {}).unwrap();
    let mut build = spawn_cabin(dir, &["build"]);
    let mut stderr = BufReader::new(build.stderr.take().unwrap());
    let mut line = read_until_blocking(&mut stderr);
    drop(tree);
    stderr.read_to_string(&mut line).unwrap();
    assert!(build.wait().unwrap().success(), "{line}");
}

#[test]
fn run_collects_after_the_program_exits() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    build_then_rename(dir);
    pass_active_days(dir, 31);
    // Both streams go to one file, which keeps the order of the writes.
    let log = dir.join("log.txt");
    let file = fs::File::create(&log).unwrap();
    let status = std_command(&cabin_with_config())
        .args(["run", "--manifest-path"])
        .arg(dir.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.join("build"))
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .status()
        .unwrap();
    let log = fs::read_to_string(&log).unwrap();
    assert!(status.success(), "{log}");
    let ran = log.find("demo-ran").expect("the program ran");
    let removed = log.find("Removed").expect("unused outputs were collected");
    assert!(ran < removed, "{log}");
    assert!(!object(dir, "main.cc").exists());
}

#[test]
fn run_holds_the_lock_until_the_program_exits() {
    require_c_and_cxx_build_tools();
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write(
        dir,
        "cabin.toml",
        r#"[package]
name = "wait"
version = "0.1.0"
c-standard = "c11"

[target.wait]
type = "executable"
sources = ["src/main.c"]
"#,
    );
    // Says it runs, then waits for its input to close.
    write(
        dir,
        "src/main.c",
        r#"#include <stdio.h>
int main(void) {
  puts("ready");
  fflush(stdout);
  while (getchar() != EOF) {}
  return 0;
}
"#,
    );
    let mut run = spawn_cabin(dir, &["run"]);
    let mut stdout = BufReader::new(run.stdout.take().unwrap());
    let mut line = String::new();
    while line.trim_end() != "ready" {
        line.clear();
        assert_ne!(
            stdout.read_line(&mut line).unwrap(),
            0,
            "the program never ran"
        );
    }
    let lock = fs::File::open(dir.join("build/.cabin-build.lock")).unwrap();
    assert!(lock.try_lock().is_err(), "held while the program runs");

    drop(run.stdin.take());
    assert!(run.wait().unwrap().success());
    lock.try_lock().unwrap();
}

/// `cabin` as a child the test talks to while it runs, isolated as
/// [`cabin()`] isolates it.
pub(super) fn spawn_cabin(dir: &Path, args: &[&str]) -> std::process::Child {
    spawn(&cabin(), dir, args)
}

/// `template`'s program and environment, for a test that needs the
/// child's streams itself.
pub(super) fn std_command(template: &Command) -> std::process::Command {
    let mut cmd = std::process::Command::new(template.get_program());
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
    cmd
}

/// [`spawn_cabin`] with `template`'s program and environment.
pub(super) fn spawn(template: &Command, dir: &Path, args: &[&str]) -> std::process::Child {
    std_command(template)
        .args(args)
        .arg("--manifest-path")
        .arg(dir.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.join("build"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Every file under `dir`, recursively.
pub(super) fn dir_files(dir: &Path) -> std::collections::BTreeSet<PathBuf> {
    let mut files = std::collections::BTreeSet::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path);
            }
        }
    }
    files
}

/// A failure to read the collection state shows its OS error once.
#[test]
fn an_unreadable_gc_state_shows_its_cause_once() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    write_minimal_project(dir);
    claim_build_dir(&dir.join("build"), dir);
    fs::create_dir_all(dir.join("build/.cabin-gc/state.json")).unwrap();
    let assert = cabin_in(dir, &["clean", "--gc"])
        .failure()
        .stdout("")
        .stderr(predicate::str::starts_with("error: "));
    let stderr = stderr_with_wrapping_joined(&assert);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}
