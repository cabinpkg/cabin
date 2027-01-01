//! End-to-end coverage for the typed config layer:
//! discovery, parsing, merging, precedence, and metadata
//! reporting.  Tests stage temp directories for the user
//! config home (via `CABIN_CONFIG_HOME`) and the workspace
//! root so they never read or write a developer's real
//! `~/.config/cabin/config.toml`.

use super::*;
use std::path::PathBuf;

fn write_user_config(home: &Path, body: &str) -> PathBuf {
    assert_fs::fixture::ChildPath::new(home)
        .create_dir_all()
        .unwrap();
    let path = home.join("config.toml");
    assert_fs::fixture::ChildPath::new(&path)
        .write_str(body)
        .unwrap();
    path
}

fn project_dir(template: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(template).unwrap();
    dir
}

const MINIMAL_PROJECT: &str = r#"[package]
name = "demo"
version = "0.1.0"
"#;

#[test]
fn metadata_without_config_emits_empty_loaded_files_block() {
    let dir = project_dir(MINIMAL_PROJECT);
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let config = &value["config"];
    assert_eq!(config["loaded_files"], serde_json::json!([]));
    assert_eq!(config["registry"], serde_json::Value::Null);
    assert_eq!(config["build"]["profile"], serde_json::Value::Null);
    assert_eq!(config["compiler_wrapper"], serde_json::Value::Null);
    assert_eq!(config["paths"]["cache_dir"], serde_json::Value::Null);
}

#[test]
fn a_config_file_named_by_a_relative_path_reports_absolute_settings() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_user_config(
        &dir.path().join("cfg"),
        r#"[paths]
build-dir = "out"
"#,
    );
    for (variable, value) in [
        ("CABIN_CONFIG", "cfg/config.toml"),
        ("CABIN_CONFIG_HOME", "cfg"),
    ] {
        let assertion = cabin_with_config()
            .args(["metadata", "--manifest-path", "cabin.toml"])
            .current_dir(dir.path())
            .env(variable, value)
            .assert()
            .success();
        let value: serde_json::Value =
            serde_json::from_slice(&assertion.get_output().stdout).unwrap();
        let build_dir = Path::new(
            value["config"]["paths"]["build_dir"]["absolute"]
                .as_str()
                .unwrap(),
        );
        assert!(
            build_dir.is_absolute() && build_dir.ends_with("cfg/out"),
            "{variable}: {}",
            build_dir.display()
        );
    }
}

/// `config.paths` names the directories a command without `--build-dir`
/// or `--cache-dir` uses: a nonempty `CABIN_BUILD_DIR` or
/// `CABIN_CACHE_DIR`, taken against the invocation directory, wins over
/// the `[paths]` setting, taken against its file's directory.
#[test]
fn metadata_reports_the_build_and_cache_dirs_a_command_uses() {
    let tmp = TempDir::new().unwrap();
    // The command's working directory comes back canonical.
    let base = cabin_fs::canonicalize(tmp.path()).unwrap();
    let project = base.join("project");
    let invocation = base.join("invocation");
    let empty_home = base.join("empty-home");
    let configured_home = base.join("configured-home");
    for dir in [&invocation, &empty_home] {
        std::fs::create_dir_all(dir).unwrap();
    }
    assert_fs::fixture::ChildPath::new(project.join("cabin.toml"))
        .write_str(MINIMAL_PROJECT)
        .unwrap();
    write_user_config(
        &configured_home,
        r#"[paths]
build-dir = "cfg-build"
cache-dir = "cfg-cache"
"#,
    );
    let view = |dir: &Path, value: &str, source: &str| {
        serde_json::json!({
            "value": value,
            "absolute": dir.join(value).to_str().unwrap(),
            "value_source": source,
        })
    };
    let config = |value| view(&configured_home, value, "user-config");
    let env = |value| view(&invocation, value, "env");
    let null = serde_json::Value::Null;
    for (home, build, cache, expected_build, expected_cache) in [
        (&empty_home, None, None, null.clone(), null.clone()),
        (
            &empty_home,
            Some("env-build"),
            Some("env-cache"),
            env("env-build"),
            env("env-cache"),
        ),
        (
            &configured_home,
            None,
            None,
            config("cfg-build"),
            config("cfg-cache"),
        ),
        // An empty variable counts as unset.
        (
            &configured_home,
            Some(""),
            Some(""),
            config("cfg-build"),
            config("cfg-cache"),
        ),
        (
            &configured_home,
            Some("env-build"),
            None,
            env("env-build"),
            config("cfg-cache"),
        ),
        (
            &configured_home,
            None,
            Some("env-cache"),
            config("cfg-build"),
            env("env-cache"),
        ),
        (
            &configured_home,
            Some("env-build"),
            Some("env-cache"),
            env("env-build"),
            env("env-cache"),
        ),
    ] {
        let mut cmd = cabin_with_config();
        cmd.current_dir(&invocation).env("CABIN_CONFIG_HOME", home);
        for (variable, value) in [("CABIN_BUILD_DIR", build), ("CABIN_CACHE_DIR", cache)] {
            if let Some(value) = value {
                cmd.env(variable, value);
            }
        }
        let paths = &metadata_config(&mut cmd, &project)["paths"];
        let case = format!("{} {build:?} {cache:?}", home.display());
        assert_eq!(paths["build_dir"], expected_build, "{case}");
        assert_eq!(paths["cache_dir"], expected_cache, "{case}");
    }
    // A build resolves `..` after a directory that does not exist yet,
    // as the OS will once it does; Windows keeps the path lexical.  The
    // cache is at the path without `..`.
    if cfg!(unix) {
        let mut cmd = cabin_with_config();
        cmd.current_dir(&invocation)
            .env("CABIN_CONFIG_HOME", &empty_home)
            .env("CABIN_BUILD_DIR", "missing/../out")
            .env("CABIN_CACHE_DIR", "missing/../cache");
        let paths = &metadata_config(&mut cmd, &project)["paths"];
        for (dir, used) in [("build_dir", "out"), ("cache_dir", "cache")] {
            assert_eq!(
                paths[dir]["absolute"],
                invocation.join(used).to_str().unwrap()
            );
        }
    }
}

#[test]
fn metadata_reports_loaded_workspace_config_file() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let loaded = value["config"]["loaded_files"]
        .as_array()
        .expect("loaded_files array");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["source"].as_str(), Some("package"));
    // The root manifest does not declare `[workspace]`, so its
    // `.cabin` dir is labeled `package`.
    let profile = &value["config"]["build"]["profile"];
    assert_eq!(profile["name"].as_str(), Some("release"));
    assert_eq!(profile["value_source"].as_str(), Some("package-config"));
}

#[test]
fn metadata_reports_runners_with_the_winning_source() {
    let dir = project_dir(MINIMAL_PROJECT);
    let user_home = TempDir::new().unwrap();
    write_user_config(
        user_home.path(),
        r#"[runner]
aarch64-unknown-linux-gnu = ["user-qemu"]
riscv64gc-unknown-linux-gnu = ["qemu-riscv64"]
"#,
    );
    write_workspace_config(
        dir.path(),
        "[runner]\naarch64-unknown-linux-gnu = [\"qemu-aarch64\", \"-L\", \"/sysroot\"]\n",
    );
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(
        value["config"]["runners"],
        serde_json::json!({
            "aarch64-unknown-linux-gnu": {
                "command": ["qemu-aarch64", "-L", "/sysroot"],
                "value_source": "package-config",
            },
            "riscv64gc-unknown-linux-gnu": {
                "command": ["qemu-riscv64"],
                "value_source": "user-config",
            },
        })
    );
}

/// A higher-priority file's `[upstream] mirrors` replaces a lower one's
/// list rather than adding to it.
#[test]
fn metadata_reports_the_upstream_mirrors_of_the_winning_file() {
    let dir = project_dir(MINIMAL_PROJECT);
    let user_home = TempDir::new().unwrap();
    write_user_config(
        user_home.path(),
        "[upstream]\nmirrors = [\"https://user.example/{sha256}\"]\n",
    );
    let metadata = || {
        let assertion = cabin_with_config()
            .args(["metadata", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .env("CABIN_CONFIG_HOME", user_home.path())
            .assert()
            .success();
        let value: serde_json::Value =
            serde_json::from_slice(&assertion.get_output().stdout).unwrap();
        value["config"]["upstream"].clone()
    };
    assert_eq!(
        metadata(),
        serde_json::json!({
            "mirrors": ["https://user.example/{sha256}"],
            "value_source": "user-config",
        })
    );
    write_workspace_config(
        dir.path(),
        r#"[upstream]
mirrors = ["https://b.example/sha256/{sha256}", "https://a.example/{sha256}"]
"#,
    );
    assert_eq!(
        metadata(),
        serde_json::json!({
            "mirrors": ["https://b.example/sha256/{sha256}", "https://a.example/{sha256}"],
            "value_source": "package-config",
        })
    );
}

#[test]
fn metadata_reports_gc_policy_with_its_sources() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[gc]
max-age = 7
max-size = "2 GiB"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(
        value["config"]["gc"],
        serde_json::json!({
            "auto": { "value": true, "value_source": "builtin-default" },
            "max_age": { "value": 7, "value_source": "package-config" },
            "max_size": { "value": 2_147_483_648_u64, "value_source": "package-config" },
        })
    );
}

fn metadata_config(cmd: &mut assert_cmd::Command, dir: &Path) -> serde_json::Value {
    let assertion = cmd
        .args(["metadata", "--manifest-path"])
        .arg(dir.join("cabin.toml"))
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    value["config"].clone()
}

#[test]
fn metadata_reports_unset_jobs_and_default_terminal_settings() {
    let dir = project_dir(MINIMAL_PROJECT);
    // `cabin()` pins `CABIN_TERM_COLOR=never`; drop it to see the default.
    let config = metadata_config(cabin().env_remove("CABIN_TERM_COLOR"), dir.path());
    // Without `CABIN_BUILD_JOBS` or `build.jobs`, Ninja picks the
    // count, so there is no number to report.
    assert_eq!(config["build"]["jobs"], serde_json::Value::Null);
    assert_eq!(
        config["term"],
        serde_json::json!({
            "color": { "value": "auto", "value_source": "builtin-default" },
            "verbosity": { "value": "normal", "value_source": "builtin-default" },
        })
    );
    // Reporting settings writes nothing.
    dir.child("build").assert(predicate::path::missing());
}

#[test]
fn metadata_reports_layered_jobs_and_user_terminal_settings() {
    let dir = project_dir(MINIMAL_PROJECT);
    let user_home = TempDir::new().unwrap();
    write_user_config(
        user_home.path(),
        r#"[build]
jobs = 2

[term]
color = "never"
verbose = true
"#,
    );
    // The package file's `jobs` wins over the user file's.
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
jobs = 6
"#,
    );
    let config = metadata_config(
        cabin_with_config()
            .env("CABIN_CONFIG_HOME", user_home.path())
            .env_remove("CABIN_TERM_COLOR"),
        dir.path(),
    );
    assert_eq!(
        config["build"],
        serde_json::json!({
            "profile": { "name": "release", "value_source": "package-config" },
            "jobs": { "value": 6, "value_source": "package-config" },
        })
    );
    assert_eq!(
        config["term"],
        serde_json::json!({
            "color": { "value": "never", "value_source": "user-config" },
            "verbosity": { "value": "verbose", "value_source": "user-config" },
        })
    );
}

#[test]
fn term_in_workspace_or_package_config_is_rejected() {
    let package = project_dir(MINIMAL_PROJECT);
    let workspace = TempDir::new().unwrap();
    workspace
        .child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"pkg\"]\n")
        .unwrap();
    workspace
        .child("pkg/cabin.toml")
        .write_str(MINIMAL_PROJECT)
        .unwrap();
    for dir in [package.path(), workspace.path()] {
        write_workspace_config(dir, "[term]\ncolor = \"always\"\n");
        for command in ["metadata", "build"] {
            let assert = cabin_with_config()
                .args([command, "--manifest-path"])
                .arg(dir.join("cabin.toml"))
                .assert()
                .failure();
            let expected = host_path(".cabin/config.toml`sets`[term]`");
            let stderr = stderr_with_wrapping_joined(&assert);
            assert!(stderr.contains(&expected), "{expected} in {stderr}");
        }
        assert!(!dir.join("build").exists());
        // With project config disabled, the file is never read.
        cabin()
            .args(["metadata", "--manifest-path"])
            .arg(dir.join("cabin.toml"))
            .assert()
            .success();
    }
}

#[test]
fn metadata_reports_env_and_cli_overrides_of_jobs_and_terminal_settings() {
    let dir = project_dir(MINIMAL_PROJECT);
    let user_home = TempDir::new().unwrap();
    write_user_config(
        user_home.path(),
        r#"[build]
jobs = 2

[term]
color = "never"
verbose = true
"#,
    );
    let with_config = || {
        let mut cmd = cabin_with_config();
        cmd.env("CABIN_CONFIG_HOME", user_home.path())
            .env_remove("CABIN_TERM_COLOR");
        cmd
    };

    let config = metadata_config(
        with_config()
            .env("CABIN_BUILD_JOBS", "3")
            .env("CABIN_TERM_COLOR", "always")
            .env("CABIN_TERM_QUIET", "1"),
        dir.path(),
    );
    assert_eq!(
        config["build"]["jobs"],
        serde_json::json!({ "value": 3, "value_source": "env" })
    );
    assert_eq!(
        config["term"],
        serde_json::json!({
            "color": { "value": "always", "value_source": "env" },
            "verbosity": { "value": "quiet", "value_source": "env" },
        })
    );

    // An empty variable counts as unset.
    let config = metadata_config(
        with_config()
            .env("CABIN_BUILD_JOBS", "")
            .env("CABIN_TERM_COLOR", ""),
        dir.path(),
    );
    assert_eq!(
        config["build"]["jobs"],
        serde_json::json!({ "value": 2, "value_source": "user-config" })
    );
    assert_eq!(config["term"]["color"]["value_source"], "user-config");

    // Global flags configure only this invocation, so, like `-j`,
    // they do not show up.
    let config = metadata_config(
        with_config()
            .args(["--color", "auto", "-q"])
            .env("CABIN_TERM_COLOR", "always"),
        dir.path(),
    );
    assert_eq!(
        config["term"],
        serde_json::json!({
            "color": { "value": "always", "value_source": "env" },
            "verbosity": { "value": "verbose", "value_source": "user-config" },
        })
    );
}

#[test]
fn metadata_rejects_invalid_jobs_like_a_build_does() {
    let dir = project_dir(MINIMAL_PROJECT);
    for value in ["0", "many"] {
        cabin()
            .args(["metadata", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .env("CABIN_BUILD_JOBS", value)
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "invalid CABIN_BUILD_JOBS value {value:?}"
            )));
    }
}

#[test]
fn metadata_reports_resolver_incompatible_standards() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        "[resolver]\nincompatible-standards = \"allow\"\n",
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let resolver = &value["config"]["resolver"];
    assert_eq!(resolver["incompatible_standards"].as_str(), Some("allow"));
    assert_eq!(resolver["value_source"].as_str(), Some("package-config"));
}

#[test]
fn metadata_reports_builtin_default_resolver_mode() {
    // No `[resolver]` key anywhere: metadata reports the effective
    // built-in `fallback`, not `null`.
    let dir = project_dir(MINIMAL_PROJECT);
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let resolver = &value["config"]["resolver"];
    assert_eq!(
        resolver["incompatible_standards"].as_str(),
        Some("fallback")
    );
    assert_eq!(resolver["value_source"].as_str(), Some("builtin-default"));
}

#[test]
fn metadata_reports_env_override_resolver_mode() {
    // The env var outranks the file value, and metadata names `env` as
    // the source, which shows why a resolution differs from the file.
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        "[resolver]\nincompatible-standards = \"fallback\"\n",
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .env("CABIN_RESOLVER_INCOMPATIBLE_STANDARDS", "allow")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let resolver = &value["config"]["resolver"];
    assert_eq!(resolver["incompatible_standards"].as_str(), Some("allow"));
    assert_eq!(resolver["value_source"].as_str(), Some("env"));
}

#[test]
fn metadata_workspace_root_label_is_workspace_when_root_declares_workspace() {
    // Pure-workspace root (no `[package]` table) carries
    // `[workspace]` so its `.cabin/config.toml` is labeled
    // `workspace`.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["pkg"]
"#,
        )
        .unwrap();
    dir.child("pkg/cabin.toml")
        .write_str(
            r#"[package]
name = "pkg"
version = "0.1.0"
"#,
        )
        .unwrap();
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let loaded = value["config"]["loaded_files"]
        .as_array()
        .expect("loaded_files array");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["source"].as_str(), Some("workspace"));
}

/// Neither a member's own file counts, nor one above the workspace, nor one
/// beside the command: they are not even read.
#[cfg(unix)]
#[test]
fn a_command_reads_the_file_of_the_users_home_and_that_of_the_workspace() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = root.join("ws");
    let member = workspace.join("member");
    write(
        &workspace,
        "cabin.toml",
        "[workspace]\nmembers = [\"member\"]\n",
    );
    write(&member, "cabin.toml", MINIMAL_PROJECT);
    let wrong = "not TOML";
    write(&member, "config.toml", wrong);
    for project in [&root, &member] {
        write_workspace_config(project, wrong);
    }
    let ours = write_workspace_config(&workspace, "[build]\nprofile = \"release\"\n");
    let home = root.join("home");
    let in_home = write_user_config(&home.join(".config/cabin"), "[build]\njobs = 3\n");
    let xdg = root.join("xdg");
    let in_xdg = write_user_config(&xdg.join("cabin"), "[build]\njobs = 5\n");
    // Relative to the member, and there.
    write_user_config(&member.join("relative/cabin"), wrong);

    for (xdg, user, jobs) in [
        (Some(xdg.as_path()), &in_xdg, 5),
        (None, &in_home, 3),
        (Some(Path::new("")), &in_home, 3),
        (Some(Path::new("relative")), &in_home, 3),
    ] {
        let mut command = cabin_with_config();
        command
            .current_dir(&member)
            .env_remove("XDG_CONFIG_HOME")
            .env(cabin_env::CABIN_CONFIG_HOME, "")
            .env("HOME", &home)
            .envs(xdg.map(|dir| ("XDG_CONFIG_HOME", dir)));
        let config = metadata_config(&mut command, &workspace);
        let files = config["loaded_files"].as_array().unwrap();
        let files = files.iter().map(|file| (&file["source"], &file["path"]));
        assert_eq!(
            files.collect::<Vec<_>>(),
            [
                (&"user".into(), &user.to_str().unwrap().into()),
                (&"workspace".into(), &ours.to_str().unwrap().into()),
            ],
            "{xdg:?}"
        );
        assert_eq!(config["build"]["jobs"]["value"], jobs, "{xdg:?}");
        assert_eq!(config["build"]["profile"]["name"], "release");
    }
}

#[test]
fn workspace_config_overrides_user_config_for_overlapping_profile_setting() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
"#,
    );
    let user_home = TempDir::new().unwrap();
    write_user_config(
        user_home.path(),
        r#"[build]
profile = "dev"
"#,
    );
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let profile = &value["config"]["build"]["profile"];
    assert_eq!(profile["name"].as_str(), Some("release"));
    assert_eq!(profile["value_source"].as_str(), Some("package-config"));
    assert_eq!(
        value["profiles"]["selected"]["name"].as_str(),
        Some("release")
    );
}

#[test]
fn cli_profile_overrides_config_default() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--profile", "dev"])
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["profiles"]["selected"]["name"].as_str(), Some("dev"));
    // `config.build.profile` still reports the config default.
    assert_eq!(
        value["config"]["build"]["profile"]["name"].as_str(),
        Some("release")
    );
}

#[test]
fn cabin_no_config_disables_discovery() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
"#,
    );
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let loaded = value["config"]["loaded_files"]
        .as_array()
        .expect("loaded_files array");
    assert!(loaded.is_empty());
    assert_eq!(value["config"]["build"]["profile"], serde_json::Value::Null);
}

#[test]
fn explicit_config_path_loads_a_specific_file() {
    let dir = project_dir(MINIMAL_PROJECT);
    let explicit = TempDir::new().unwrap();
    let explicit_path = explicit.path().join("explicit.toml");
    assert_fs::fixture::ChildPath::new(&explicit_path)
        .write_str(
            r#"[build]
profile = "release"
"#,
        )
        .unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG", &explicit_path)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let loaded = value["config"]["loaded_files"]
        .as_array()
        .expect("loaded_files array");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["source"].as_str(), Some("explicit"));
    assert_eq!(loaded[0]["path"].as_str(), explicit_path.to_str());
    assert_eq!(
        value["profiles"]["selected"]["name"].as_str(),
        Some("release")
    );
}

#[test]
fn explicit_config_path_missing_yields_clear_error() {
    let dir = project_dir(MINIMAL_PROJECT);
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env(
            "CABIN_CONFIG",
            "/definitely/not/a/real/path/cabin/config.toml",
        )
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("requestedexplicitly"),
        "expected explicit-config rejection, got: {stderr}"
    );
}

#[test]
fn invalid_top_level_table_in_config_yields_clear_error() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[networking]
mode = "offline"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("unknowntop-levelconfigtable"),
        "expected unknown-table error, got: {stderr}"
    );
}

#[test]
fn auth_token_keys_in_config_are_rejected() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[auth]
token = "secret"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("doesnothandlecredentials"),
        "expected auth rejection, got: {stderr}"
    );
}

#[test]
fn target_conditioned_config_table_yields_clear_error() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[target.'cfg(os = "linux")'.toolchain]
cxx = "clang++"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("target-conditionedconfigtablesarenotsupported"),
        "expected target-conditioned rejection, got: {stderr}"
    );
}

#[test]
fn registry_path_url_conflict_yields_clear_error() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[registry]
index-path = "registry"
index-url = "https://example.com/index"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(stderr.contains("cabin::config::load_failed"), "{stderr}");
    assert!(
        stderr.contains(&host_path(".cabin/config.toml")),
        "{stderr}"
    );
    let reason = "config key `registry.index-path` conflicts with `registry.index-url`; \
                  choose only one at the same precedence level"
        .replace(' ', "");
    assert_eq!(stderr.matches(&reason).count(), 1, "{stderr}");
}

/// A config error shows each cause in its chain once, however deep the
/// cause sits.
#[test]
fn config_errors_show_each_cause_once() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(dir.path(), "[runner]\nnot-a-triple = [\"qemu\"]\n");
    let user_home = TempDir::new().unwrap();
    for (variable, value, cause) in [
        (
            "CABIN_CONFIG_HOME",
            user_home.path().as_os_str(),
            "names no operating system Cabin recognizes",
        ),
        (
            "CABIN_CONFIG",
            dir.path().join("missing.toml").as_os_str(),
            "(os error",
        ),
        ("CABIN_NO_CONFIG", "maybe".as_ref(), "expected one of"),
    ] {
        let assertion = cabin_with_config()
            .args(["metadata", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .env(variable, value)
            .assert()
            .failure()
            .stdout("");
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert_eq!(
            stderr.matches(&cause.replace(' ', "")).count(),
            1,
            "{variable}: {stderr}"
        );
    }
}

#[test]
fn whitespace_compiler_wrapper_in_config_yields_clear_error() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[build]
compiler-wrapper = "   "
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("compiler-wrapper") && stderr.contains("mustnotbeempty"),
        "expected wrapper-value error, got: {stderr}"
    );
}

#[test]
fn registry_index_path_default_resolves_relative_to_workspace_config() {
    let dir = project_dir(MINIMAL_PROJECT);
    write_workspace_config(
        dir.path(),
        r#"[registry]
index-path = "registry"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let registry = &value["config"]["registry"];
    assert_eq!(registry["kind"].as_str(), Some("path"));
    let resolved = registry["value"]
        .as_str()
        .expect("registry path is reported as a string");
    assert!(
        resolved.ends_with(&host_path("/.cabin/registry")),
        "expected the relative `registry` path to resolve against the config directory, got: {resolved}",
    );
    assert_eq!(registry["value_source"].as_str(), Some("package-config"));
}

/// Compare both published files for the demo fixture in separate
/// output directories so a previous run cannot mask a missing write.
pub(super) fn package_ignoring_config(manifest: &Path) -> (String, Vec<u8>) {
    let package = |mut cmd: Command| {
        let out = TempDir::new().unwrap();
        cmd.args(["package", "--manifest-path"])
            .arg(manifest)
            .arg("--output-dir")
            .arg(out.path())
            .assert()
            .success();
        (
            fs::read_to_string(out.path().join("demo-0.1.0.json")).unwrap(),
            fs::read(out.path().join("demo-0.1.0.zip")).unwrap(),
        )
    };
    let (body, archive) = package(cabin_with_config());
    let (plain, bytes) = package(cabin());
    assert_eq!(body, plain);
    assert_eq!(archive, bytes);
    (body, archive)
}

/// Each file that can name an index, as a path and as a URL.
#[test]
fn metadata_reports_the_registry_of_each_kind_of_config_file() {
    let workspace = format!("{MINIMAL_PROJECT}[workspace]\nmembers = []\n");
    for (manifest, file, source) in [
        (MINIMAL_PROJECT, "home/config.toml", "user-config"),
        (MINIMAL_PROJECT, "named.toml", "explicit-config"),
        (MINIMAL_PROJECT, ".cabin/config.toml", "package-config"),
        (workspace.as_str(), ".cabin/config.toml", "workspace-config"),
    ] {
        let dir = project_dir(manifest);
        let index = dir.path().join("index");
        for (key, kind, value) in [
            ("index-path", "path", index.to_str().unwrap()),
            ("index-url", "url", "https://example.com/index"),
        ] {
            dir.child(file)
                .write_str(&format!("[registry]\n{key} = '{value}'\n"))
                .unwrap();
            let mut command = cabin_with_config();
            command.env("CABIN_CONFIG_HOME", dir.path().join("home"));
            if file == "named.toml" {
                command.env("CABIN_CONFIG", dir.path().join(file));
            }
            assert_eq!(
                metadata_config(&mut command, dir.path())["registry"],
                serde_json::json!({ "kind": kind, "value": value, "value_source": source })
            );
        }
    }
}

#[test]
fn config_does_not_appear_in_published_package_metadata() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#,
        )
        .unwrap();
    dir.child("src/lib.cc")
        .write_str("int demo() { return 0; }\n")
        .unwrap();
    write_workspace_config(
        dir.path(),
        r#"[build]
profile = "release"
compiler-wrapper = "ccache"
"#,
    );
    let metadata = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--no-compiler-wrapper")
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&metadata.get_output().stdout).unwrap();
    assert_eq!(value["config"]["build"]["profile"]["name"], "release");
    assert_eq!(value["config"]["compiler_wrapper"]["request"], "ccache");
    let (body, archive) = package_ignoring_config(&dir.path().join("cabin.toml"));
    let document: serde_json::Value = serde_json::from_str(&body).unwrap();
    for field in ["compiler_wrapper", "compiler-wrapper", "build", "config"] {
        assert!(document.get(field).is_none(), "{body}");
    }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).unwrap();
    for i in 0..zip.len() {
        let path = zip.by_index(i).unwrap().name().unwrap().into_owned();
        assert!(
            !path.contains(".cabin"),
            "archive must not contain .cabin entries, found: {path}",
        );
    }
}

#[test]
fn cli_index_path_overrides_config_registry() {
    // Each index offers a different `fmt` version, so the resolved
    // version names the index that was read.
    let dir = project_dir(
        r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
    );
    // The CLI index holds the lower version, so reading both would pick
    // the config index's.
    for (index, version) in [("config-index", "10.2.1"), ("cli-index", "10.1.0")] {
        dir.child(format!("{index}/fmt.json"))
            .write_str(&format!(
                r#"{{ "schema": 1, "name": "fmt", "versions": {{ "{version}": {{ "license": "MIT", "dependencies": {{}} }} }} }}"#
            ))
            .unwrap();
    }
    write_workspace_config(
        dir.path(),
        r#"[registry]
index-path = "../config-index"
"#,
    );
    let user_home = TempDir::new().unwrap();
    cabin_with_config()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(dir.path().join("cli-index"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("fmt 10.1.0"));
}

#[test]
fn no_index_anywhere_for_a_versioned_dep_uses_the_default_registry() {
    // When versioned deps need an index source and neither CLI nor
    // config supplies one, the default hosted registry applies.
    // `--offline` observes that without network traffic: the error
    // names the default URL.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["resolve", "--offline", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("`https://registry.cabinpkg.com/`"),
        "expected the offline error to name the default registry, got: {stderr}"
    );
}

#[test]
fn source_replacement_applies_to_the_default_registry() {
    // The default hosted registry behaves like a config-supplied
    // URL: a `[source-replacement]` entry for its origin reroutes
    // the whole pipeline, so a project with nothing but versioned
    // deps resolves entirely from the local mirror.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    let user_home = TempDir::new().unwrap();
    user_home
        .child("mirror/fmt.json")
        .write_str(
            r#"{ "schema": 1, "name": "fmt", "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } } }"#,
        )
        .unwrap();
    // Absolute path with forward slashes: TOML-safe on every
    // platform (Windows accepts `/` separators).
    let mirror = user_home
        .path()
        .join("mirror")
        .display()
        .to_string()
        .replace('\\', "/");
    user_home
        .child("config.toml")
        .write_str(&format!(
            "[source-replacement]\n\"https://registry.cabinpkg.com\" = {{ index-path = \"{mirror}\" }}\n",
        ))
        .unwrap();
    cabin_with_config()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("fmt 10.2.1"));
}

#[test]
fn source_replacement_index_path_resolves_against_its_config_file() {
    // Run from the project root, where `../mirror` names a different
    // directory than it does from `.cabin/`.  The lockfile keeps the
    // path as written so it carries no machine-local state.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    dir.child("mirror/fmt.json")
        .write_str(
            r#"{ "schema": 1, "name": "fmt", "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } } }"#,
        )
        .unwrap();
    write_workspace_config(
        dir.path(),
        "[source-replacement]\n\"https://registry.cabinpkg.com\" = { index-path = \"../mirror\" }\n",
    );
    let user_home = TempDir::new().unwrap();
    cabin_with_config()
        .current_dir(dir.path())
        .arg("resolve")
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("fmt 10.2.1"));
    let lock = fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    assert!(lock.contains("replacement = \"../mirror\""), "{lock}");
}

#[cfg(unix)]
#[test]
fn metadata_reports_config_supplied_toolchain_cxx() {
    let dir = project_dir(MINIMAL_PROJECT);
    let bin = TempDir::new().unwrap();
    // A bare name: a project's own config names a tool by path only
    // when the user trusts the project.
    let _cxx = fake_tool_with_output(bin.path(), "fake-clang++", "clang version 17.0.6\n", "", 0);
    let _ar = fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    write_workspace_config(dir.path(), "[toolchain]\ncxx = \"fake-clang++\"\n");
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .env("PATH", bin.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let cxx_view = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(cxx_view["spec"].as_str(), Some("fake-clang++"));
    assert_eq!(cxx_view["source"].as_str(), Some("package-config"));
    assert_eq!(
        value["config"]["toolchain"]["cxx"]["value_source"].as_str(),
        Some("package-config")
    );
}

#[cfg(unix)]
#[test]
fn cxx_env_overrides_config_toolchain_cxx() {
    let dir = project_dir(MINIMAL_PROJECT);
    let bin = TempDir::new().unwrap();
    let env_cxx = fake_tool_with_output(bin.path(), "env-clang++", "clang version 17.0.6\n", "", 0);
    let config_cxx = fake_tool_with_output(
        bin.path(),
        "config-clang++",
        "clang version 17.0.6\n",
        "",
        0,
    );
    let _ar = fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    write_workspace_config(
        dir.path(),
        &format!(
            r#"[toolchain]
cxx = "{cxx}"
"#,
            cxx = config_cxx.display()
        ),
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .env("PATH", bin.path())
        .env("CXX", &env_cxx)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let cxx_view = &value["toolchain"]["tools"]["cxx"];
    assert_eq!(cxx_view["spec"].as_str(), Some(env_cxx.to_str().unwrap()));
    assert_eq!(cxx_view["source"].as_str(), Some("env"));
}

#[cfg(unix)]
#[test]
fn config_supplies_compiler_wrapper_default() {
    let dir = project_dir(MINIMAL_PROJECT);
    let bin = TempDir::new().unwrap();
    let _cxx = fake_tool_with_output(bin.path(), "c++", "clang version 17.0.6\n", "", 0);
    let _ar = fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    let _ccache = fake_tool_with_output(bin.path(), "ccache", "ccache version 4.10.2\n", "", 0);
    write_workspace_config(
        dir.path(),
        r#"[build]
compiler-wrapper = "ccache"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .env("PATH", bin.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let wrapper = &value["toolchain"]["compiler_wrapper"];
    assert_eq!(wrapper["kind"].as_str(), Some("ccache"));
    assert_eq!(wrapper["source"].as_str(), Some("package-config"));
    assert_eq!(
        value["config"]["compiler_wrapper"]["request"].as_str(),
        Some("ccache")
    );
}

#[cfg(unix)]
#[test]
fn no_compiler_wrapper_flag_overrides_config_default() {
    let dir = project_dir(MINIMAL_PROJECT);
    let bin = TempDir::new().unwrap();
    let _cxx = fake_tool_with_output(bin.path(), "c++", "clang version 17.0.6\n", "", 0);
    let _ar = fake_tool_with_output(bin.path(), "ar", "GNU ar 2.40\n", "", 0);
    write_workspace_config(
        dir.path(),
        r#"[build]
compiler-wrapper = "ccache"
"#,
    );
    let user_home = TempDir::new().unwrap();
    let assertion = cabin_with_config()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--no-compiler-wrapper"])
        .env("CABIN_CONFIG_HOME", user_home.path())
        .env("PATH", bin.path())
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(value["toolchain"]["compiler_wrapper"].is_null());
    // The config block still records the default.
    assert_eq!(
        value["config"]["compiler_wrapper"]["request"].as_str(),
        Some("ccache")
    );
}

#[test]
fn config_does_not_change_lockfile_layout() {
    // A `[registry]` config setting must not bleed into the
    // lockfile shape: resolving through the config yields the same
    // `cabin.lock` as resolving the same index through the CLI.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#,
        )
        .unwrap();
    write_workspace_config(
        dir.path(),
        r#"[registry]
index-path = "registry"
"#,
    );
    let index = dir.path().join(".cabin/registry");
    dir.child(".cabin/registry/fmt.json")
        .write_str(
            r#"{ "schema": 1, "name": "fmt", "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } } }"#,
        )
        .unwrap();
    let user_home = TempDir::new().unwrap();
    cabin_with_config()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .env("CABIN_CONFIG_HOME", user_home.path())
        .assert()
        .success();
    let lockfile = dir.path().join("cabin.lock");
    let from_config = fs::read_to_string(&lockfile).unwrap();
    assert!(from_config.contains("name = \"fmt\""), "{from_config}");

    fs::remove_file(&lockfile).unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), from_config);
}

/// Errors quote these files, so a mistake in one must not show the credentials
/// that stand there, and still has to be easy to find.
#[test]
fn a_mistake_in_a_toml_file_is_shown_without_credentials() {
    for (file, text, command, shown) in [
        (
            ".cabin/config.toml",
            "registry.index-url = https://user:SECRET@example.com/index",
            &["metadata"][..],
            "line1,column22|1|registry.index-url=https://***********@example.com/index|^",
        ),
        // `\u` starts an escape.
        (
            ".cabin/config.toml",
            r#"registry.index-url = "https://DOMAIN\user:SECRET@example.com/index""#,
            &["metadata"],
            "toofewunicodevaluedigits",
        ),
        (
            ".cabin/config.toml",
            r#"upstream.mirrors = "https://user:SECRET@example.com/{sha256}""#,
            &["metadata"],
            "expectedasequence",
        ),
        (
            ".cabin/config.toml",
            r#"registry.token = "cabin_ses_SECRET-SECRET-SECRET-SECRET-SECRET""#,
            &["metadata"],
            "unknownfield`token`",
        ),
        // The mistake is on the next line.
        (
            "cabin.toml",
            "[package]\nhomepage = \"https://user:SECRET@example.com/\"\nlicense = MIT",
            &["metadata"],
            "stringvaluesmustbequoted",
        ),
        // A URL where another value belongs.
        (
            "cabin.toml",
            r#"
            package = { name = "app", version = "0.1.0" }
            dependencies = { "a/b" = "https://user:SECRET@example.com/b.zip" }
            "#,
            &["metadata"],
            "invalidversionrequirement",
        ),
        (
            "home/config.toml",
            r#"registry.index-path = "https://user:SECRET@example.com/index""#,
            &["info", "a/b"],
            "isnotadirectory",
        ),
        (
            "cabin.lock",
            "url = https://user:SECRET@example.com/",
            &["tree"],
            "line1,column7",
        ),
        // This is a warning.
        (
            "home/credentials.toml",
            r#"registries."https://example.com" = "cabin_ses_SECRET-SECRET-SECRET-SECRET-SECRET""#,
            &["logout", "--index-url", "https://example.com"],
            "invalidtype",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
            .unwrap();
        dir.child(file).write_str(text).unwrap();
        let assertion = cabin_with_config()
            .args(command)
            .current_dir(dir.path())
            .env("CABIN_CONFIG_HOME", dir.path().join("home"))
            .assert();
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert!(stderr.contains(shown), "{text}: {stderr}");
        assert!(!stderr.contains("SECRET"), "{text}: {stderr}");
    }
}

/// The same for a value on the command line.
#[test]
fn a_mistake_on_the_command_line_is_shown_without_credentials() {
    let url = "https://user:SECRET@example.com/a/b";
    let token = "cabin_ses_SECRET-SECRET-SECRET-SECRET-SECRET";
    for (args, shown) in [
        (&["add", url][..], "name`https://***********`"),
        (&["info", url], "name`https://***********`"),
        (&["install", url], "name`https://***********`"),
        (
            &["-Z", "remote-registry", "yank", url],
            "spec`https://***********@example.com/a/b`",
        ),
        // The first `@` can be in the password, and another URL before it.
        (
            &["info", "https://me@example.com:SECRET@example.com"],
            "name`https://*********************`",
        ),
        (
            &["info", "https://example.com/https://user:SECRET@h"],
            "name`https://example.com/https://***********`",
        ),
        // A password with a space, a URL without its scheme, and values of
        // which an error shows a part.
        (
            &["info", "https://user:SECRET SECRET@h"],
            "name`https://******************`",
        ),
        (
            &[
                "-Z",
                "remote-registry",
                "yank",
                "https://user:SECRET SECRET@h",
            ],
            "spec`https://******************@h`",
        ),
        (
            &["build", "--target", " https://user:SECRET SECRET@h"],
            "https://******************@h",
        ),
        (
            &[
                "install",
                "--path",
                ".",
                "-F",
                "https://user:SECRET,SECRET@h",
            ],
            "https://******************@h",
        ),
        (
            &["build", "-F", "https://user:SECRET,SECRET@h"],
            "https://******************@h",
        ),
        (
            &["explain", "feature", "https://user:SECRET/x@h"],
            "https:/",
        ),
        (
            &["new", "https://user:SECRET/x@h"],
            "directoryof`https://*************@h`",
        ),
        (
            &["info", "a/b@https://user:SECRET SECRET@h"],
            "version`https://******************@h`",
        ),
        (&["info", "user:SECRET@h/x"], "name`user:******`"),
        (
            &["init", "--name", r"https:\\user:SECRET/x@h"],
            "thescopeof",
        ),
        // Neither has a password.
        (&["info", "fmtlib::fmt@10"], "name`fmtlib::fmt`"),
        (
            &["info", "https://github.com/fmtlib/fmt@10"],
            "name`https://github.com/fmtlib/fmt`",
        ),
        // These errors are clap's.
        (&["build", "--target", url], "https://***********@example"),
        (&["login", token], "unexpectedargument'cabin_"),
        (&["--color", "always", "login", token], "unexpectedargument"),
    ] {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
            .unwrap();
        let assertion = cabin()
            .args(args)
            .current_dir(dir.path())
            .assert()
            .failure();
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert!(stderr.contains(shown), "{args:?}: {stderr}");
        assert!(!stderr.contains("SECRET"), "{args:?}: {stderr}");
    }
}
