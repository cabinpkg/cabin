//! The release-packaging contracts a published archive depends on
//! (cargo-binstall declares `pkg-fmt = "txz"` against these names).
//!
//! Unix-only: the archive on this path is `tar -cJf`'s, and `tar` is
//! what unpacks it for the layout assertion.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use assert_fs::prelude::*;
use xtask_dist::build::{Config, Record, digest};

/// The host, whose dependencies this workspace build has already fetched.
const TARGET: &str = if cfg!(target_os = "macos") {
    "aarch64-apple-darwin"
} else if cfg!(target_arch = "aarch64") {
    "aarch64-unknown-linux-gnu"
} else {
    "x86_64-unknown-linux-gnu"
};

fn tool(dir: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xtask-dist"))
        .args(arguments)
        .current_dir(dir)
        .output()
        .expect("the tool is runnable")
}

fn documents(root: &assert_fs::TempDir) {
    root.child("README.md").write_str("readme").unwrap();
    root.child("LICENSE").write_str("license").unwrap();
}

/// A tag build prints the archive path and includes exactly the binary
/// and its release documents under the package directory.
#[test]
fn a_tag_build_packages_the_binary_and_notices() {
    let root = assert_fs::TempDir::new().unwrap();
    let package = format!("cabin-0.14.0-{TARGET}");
    let archive = format!("{package}.tar.xz");
    let release = root.path().join(format!("target/{TARGET}/release"));
    fs::create_dir_all(&release).unwrap();
    fs::write(release.join("cabin"), b"binary bytes").unwrap();
    fs::set_permissions(release.join("cabin"), fs::Permissions::from_mode(0o755)).unwrap();
    // macOS tar archives an extended attribute as an AppleDouble file.
    #[cfg(target_os = "macos")]
    assert!(
        Command::new("xattr")
            .args(["-w", "dev.cabin.test", "1"])
            .arg(release.join("cabin"))
            .status()
            .unwrap()
            .success()
    );
    documents(&root);

    let run = tool(
        root.path(),
        &[
            "package",
            "--target",
            TARGET,
            "--ref-name",
            "0.14.0",
            "--ref-type",
            "tag",
            "--sha",
            "0123456789abcdef",
        ],
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), format!("{archive}\n"));

    // Count AppleDouble entries too. macOS tar normally hides them.
    let (tar, options): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("bsdtar", &["--options", "tar:!mac-ext"])
    } else {
        ("tar", &[])
    };
    let listing = Command::new(tar)
        .args(options)
        .args(["-tf", &archive])
        .current_dir(root.path())
        .output()
        .expect("tar is runnable");
    assert!(listing.status.success());
    let mut entries: Vec<&str> = std::str::from_utf8(&listing.stdout)
        .expect("tar lists UTF-8 names")
        .lines()
        .collect();
    entries.sort_unstable();
    assert_eq!(
        entries,
        [
            "",
            "COPYRIGHT-library.html",
            "LICENSE",
            "README.md",
            "THIRD-PARTY-NOTICES.txt",
            "cabin",
        ]
        .map(|name| format!("{package}/{name}"))
    );

    // The executable bit rides the archive: cargo-binstall unpacks and
    // runs the binary as-is.
    let unpacked = root.path().join("unpacked");
    fs::create_dir(&unpacked).unwrap();
    let extract = Command::new("tar")
        .args(["-xf", &format!("../{archive}")])
        .current_dir(&unpacked)
        .status()
        .expect("tar is runnable");
    assert!(extract.success());
    let mode = fs::metadata(unpacked.join(&package).join("cabin"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "the binary lost its executable bit");

    let notices = fs::read_to_string(unpacked.join(&package).join("THIRD-PARTY-NOTICES.txt"));
    assert!(
        notices
            .unwrap()
            .ends_with(include_str!("../src/bundled-notices.txt"))
    );
}

/// Package `binary` and return the archive's path.
fn package(root: &assert_fs::TempDir, binary: &str) -> String {
    let cabin = root.child(format!("target/{TARGET}/release/cabin"));
    cabin.write_str(binary).unwrap();
    fs::set_permissions(cabin.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let package = tool(
        root.path(),
        &[
            "package",
            "--target",
            TARGET,
            "--ref-name",
            "main",
            "--sha",
            "0123456789abcdef",
        ],
    );
    assert!(package.status.success());
    String::from_utf8(package.stdout).unwrap()
}

/// Write `record.json` of a build that made `binary`.
fn record(root: &assert_fs::TempDir, binary: &[u8]) {
    let record = Record {
        config: Config::A,
        target: TARGET.to_owned(),
        source: String::new(),
        rustc: String::new(),
        link: String::new(),
        sha256: digest(binary),
        bytes: binary.len() as u64,
        profile: None,
        compile_seconds: 1.0,
        total_seconds: 1.0,
        disk_bytes: 1,
        peak_rss_bytes: None,
    };
    let record = serde_json::to_string(&record).unwrap();
    root.child("record.json").write_str(&record).unwrap();
}

/// `check` unpacks what `package` made and runs the binary inside it:
/// one that reports the workspace version passes, any other fails. So
/// does an archive whose documents differ from the checkout's, or whose
/// binary is not the one that the build recorded.
#[test]
fn check_runs_the_packaged_binary_and_compares_its_version() {
    let version = env!("CARGO_PKG_VERSION");
    let root = assert_fs::TempDir::new().unwrap();
    documents(&root);
    package(&root, "");
    let notices = root.child(format!("target/{TARGET}/release/THIRD-PARTY-NOTICES.txt"));
    let notices = fs::read_to_string(notices.path()).unwrap();
    // A binary names its crates in the paths of its panic messages.
    let listed = notices
        .split('/')
        .find_map(|part| part.split_once(".crate\n"))
        .expect("the notices list a crate")
        .0;
    for (prints, passes) in [(version, true), ("0.0.0", false)] {
        documents(&root);
        let archive = package(
            &root,
            &format!(
                "#!/bin/sh\n# /registry/src/index/{listed}/src/lib.rs\necho 'cabin {prints}'\n"
            ),
        );

        let check = tool(
            root.path(),
            &[
                "check",
                archive.trim_end(),
                "--target",
                TARGET,
                "--ref-name",
                "main",
            ],
        );
        let stderr = String::from_utf8_lossy(&check.stderr);
        assert_eq!(check.status.success(), passes, "{prints}: {stderr}");
        assert_eq!(passes, !stderr.contains("not \"cabin "), "{stderr}");

        // The record is of the binary with the right version.
        if passes {
            let binary = fs::read(root.path().join(format!("target/{TARGET}/release/cabin")));
            record(&root, &binary.unwrap());
        }
        let check = tool(
            root.path(),
            &[
                "check",
                archive.trim_end(),
                "--target",
                TARGET,
                "--record",
                "record.json",
                "--ref-name",
                "main",
            ],
        );
        let stderr = String::from_utf8_lossy(&check.stderr);
        assert_eq!(check.status.success(), passes, "{prints}: {stderr}");
        assert_eq!(
            passes,
            !stderr.contains("which is not in the build's record"),
            "{stderr}"
        );

        root.child("LICENSE").write_str("changed").unwrap();
        let check = tool(
            root.path(),
            &[
                "check",
                archive.trim_end(),
                "--target",
                TARGET,
                "--ref-name",
                "main",
            ],
        );
        let stderr = String::from_utf8_lossy(&check.stderr);
        assert!(!check.status.success());
        assert!(stderr.contains("differs from LICENSE"), "{stderr}");
    }
}
