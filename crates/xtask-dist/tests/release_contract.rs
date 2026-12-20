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
    root.child("crates/xtask-dist/THIRD-PARTY-NOTICES.txt")
        .write_str("notices")
        .unwrap();
}

/// A tag build prints the archive path and includes exactly the binary
/// and its release documents under the package directory.
#[test]
fn a_tag_build_packages_the_binary_and_notices() {
    let root = assert_fs::TempDir::new().unwrap();
    let release = root.path().join("target/triple/release");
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
            "triple",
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
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "cabin-0.14.0-triple.tar.xz\n"
    );

    // Count AppleDouble entries too. macOS tar normally hides them.
    let (tar, options): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("bsdtar", &["--options", "tar:!mac-ext"])
    } else {
        ("tar", &[])
    };
    let listing = Command::new(tar)
        .args(options)
        .args(["-tf", "cabin-0.14.0-triple.tar.xz"])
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
            "cabin-0.14.0-triple/",
            "cabin-0.14.0-triple/COPYRIGHT-library.html",
            "cabin-0.14.0-triple/LICENSE",
            "cabin-0.14.0-triple/README.md",
            "cabin-0.14.0-triple/THIRD-PARTY-NOTICES.txt",
            "cabin-0.14.0-triple/cabin",
        ]
    );

    // The executable bit rides the archive: cargo-binstall unpacks and
    // runs the binary as-is.
    let unpacked = root.path().join("unpacked");
    fs::create_dir(&unpacked).unwrap();
    let extract = Command::new("tar")
        .args(["-xf", "../cabin-0.14.0-triple.tar.xz"])
        .current_dir(&unpacked)
        .status()
        .expect("tar is runnable");
    assert!(extract.success());
    let mode = fs::metadata(unpacked.join("cabin-0.14.0-triple/cabin"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "the binary lost its executable bit");
}

/// `check` unpacks what `package` made and runs the binary inside it:
/// one that reports the workspace version passes, any other fails. So
/// does an archive whose documents differ from the checkout's.
#[test]
fn check_runs_the_packaged_binary_and_compares_its_version() {
    let version = env!("CARGO_PKG_VERSION");
    for (prints, passes) in [(version, true), ("0.0.0", false)] {
        let root = assert_fs::TempDir::new().unwrap();
        let release = root.path().join("target/triple/release");
        fs::create_dir_all(&release).unwrap();
        fs::write(
            release.join("cabin"),
            format!("#!/bin/sh\necho 'cabin {prints}'\n"),
        )
        .unwrap();
        fs::set_permissions(release.join("cabin"), fs::Permissions::from_mode(0o755)).unwrap();
        documents(&root);
        let package = tool(
            root.path(),
            &[
                "package",
                "--target",
                "triple",
                "--ref-name",
                "main",
                "--sha",
                "0123456789abcdef",
            ],
        );
        assert!(package.status.success());
        let archive = String::from_utf8(package.stdout).unwrap();

        let check = tool(
            root.path(),
            &["check", archive.trim_end(), "--ref-name", "main"],
        );
        let stderr = String::from_utf8_lossy(&check.stderr);
        assert_eq!(check.status.success(), passes, "{prints}: {stderr}");
        assert_eq!(passes, !stderr.contains("not \"cabin "), "{stderr}");

        root.child("LICENSE").write_str("changed").unwrap();
        let check = tool(
            root.path(),
            &["check", archive.trim_end(), "--ref-name", "main"],
        );
        let stderr = String::from_utf8_lossy(&check.stderr);
        assert!(!check.status.success());
        assert!(stderr.contains("differs from LICENSE"), "{stderr}");
    }
}
