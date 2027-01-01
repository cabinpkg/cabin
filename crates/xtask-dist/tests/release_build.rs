//! `cargo dist-build` against a toolchain of scripts: what it asks of
//! Cargo, which binary it leaves, and when it refuses.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use assert_cmd::Command;
use assert_cmd::assert::Assert;
use assert_fs::TempDir;
use assert_fs::prelude::*;
use predicates::prelude::*;
use xtask_dist::build::Record;

/// A build writes its environment into the binary, so that each binary
/// tells how it was made.
const CARGO: &str = r#"#!/bin/sh
case "$1 $2" in
"perf train")
    test "$FAULT" = training && exit 3
    # Cargo must find the running `cargo perf` as it was built.
    test "$CARGO_MANIFEST_DIR$CARGO_PKG_NAME$CARGO_PROFILE_DEV_DEBUG" = 0 || exit 4
    mkdir -p "$6/scenario"
    echo counts > "$6/scenario/1.profraw"
    echo '{"version": 7}' > "$6/recipe.json"
    exit ;;
esac
for argument; do directory=$argument; done
mkdir -p "$directory/triple/release"
echo "$CARGO_ENCODED_RUSTFLAGS|$CARGO_PROFILE_RELEASE_LTO|$CARGO_PROFILE_RELEASE_CODEGEN_UNITS" \
    > "$directory/triple/release/cabin"
lto='-C lto=thin'
test "$CARGO_PROFILE_RELEASE_LTO" = fat && test "$FAULT" != flags && lto='-C lto=fat'
test "$FAULT" = units && CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
echo "     Running \`rustc --crate-name cabin main.rs --crate-type bin -C opt-level=3 $lto ${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:+-C codegen-units=1} -o x\`" >&2
case "$CARGO_ENCODED_RUSTFLAGS" in
*profile-use*) test "$FAULT" = stale && echo 'warning: f: function control flow change detected (hash mismatch)' >&2 ;;
esac
exit 0
"#;

const RUSTC: &str = r#"#!/bin/sh
case "$1" in
--print) echo "$SYSROOT" ;;
*) echo 'host: triple' ;;
esac
"#;

const RUSTUP: &str = r#"#!/bin/sh
test "$*" = 'component add llvm-tools' || exit 1
mkdir -p "$SYSROOT/lib/rustlib/triple/bin"
cp "$SYSROOT/component" "$SYSROOT/lib/rustlib/triple/bin/llvm-profdata"
"#;

const PROFDATA: &str = r#"#!/bin/sh
if test "$1" = merge; then
    cat "$(cat "$4")" > "$6"
    test "$FAULT" = merge && echo 'warning: a profile was malformed' >&2
    exit 0
fi
for name in 14cabin_artifact 11cabin_build 11cabin_index 14cabin_lockfile 14cabin_manifest \
    11cabin_ninja 13cabin_package 14cabin_resolver 15cabin_toolchain 12cabin_vendor \
    15cabin_workspace 7pubgrub; do
    count=1
    test "$FAULT" = untrained && test $name = 7pubgrub && count=0
    printf '  _R%s3run:\n    Block counts: [%s]\n' $name $count
done
"#;

fn build(config: &str, fault: &str) -> (TempDir, Assert) {
    let root = TempDir::new().unwrap();
    let script = |path: &str, text: &str| {
        let file = root.child(path);
        file.write_str(text).unwrap();
        fs::set_permissions(file.path(), fs::Permissions::from_mode(0o755)).unwrap();
    };
    script("bin/cargo", CARGO);
    script("bin/rustc", RUSTC);
    script("bin/git", "#!/bin/sh\necho 0123abc\n");
    script("bin/rustup", RUSTUP);
    script("component", PROFDATA);
    // An earlier plain build, whose binary Cargo linked from its own.
    if fault.is_empty() {
        let release = root.child("target/triple/release/cabin");
        root.child("cargos").write_str("plain").unwrap();
        fs::create_dir_all(release.path().parent().unwrap()).unwrap();
        fs::hard_link(root.child("cargos").path(), release.path()).unwrap();
    }
    let path = std::env::var("PATH").unwrap();
    let ended = Command::new(env!("CARGO_BIN_EXE_xtask-dist"))
        .args(["build", "--target", "triple", "--config", config])
        .current_dir(root.path())
        .env(
            "PATH",
            format!("{}:{path}", root.child("bin").path().display()),
        )
        .env("CARGO", root.child("bin/cargo").path())
        .env("SYSROOT", root.path())
        .env("FAULT", fault)
        // The caller's own settings must not reach the binary.
        .env("RUSTFLAGS", "-Ctarget-cpu=native")
        .env("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "4")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .assert();
    (root, ended)
}

fn built(config: &str) -> (TempDir, String, Record) {
    let (root, ended) = build(config, "");
    ended.success();
    let binary = fs::read_to_string(root.child("target/triple/release/cabin").path()).unwrap();
    root.child("cargos").assert("plain");
    let record = fs::read(root.child("target/dist-build/record.json").path()).unwrap();
    (root, binary, serde_json::from_slice(&record).unwrap())
}

#[test]
fn the_release_directory_gets_the_binary_of_the_configuration() {
    for (config, settings) in [("a", "||"), ("b", "||1"), ("c", "|fat|1")] {
        let (root, binary, record) = built(config);
        // No failure to install the profile tools can stop these.
        root.child("lib").assert(predicate::path::missing());
        assert_eq!(binary, format!("{settings}\n"), "{config}");
        assert!(record.profile.is_none());
        assert_eq!(record.sha256, xtask_dist::build::digest(binary.as_bytes()));
    }
    for (config, settings) in [("d", "||"), ("e", "||1"), ("f", "|fat|1")] {
        let (root, binary, record) = built(config);
        // Never the instrumented binary.
        let (flag, rest) = binary.split_once('|').unwrap();
        assert!(flag.starts_with("-Cprofile-use="), "{binary}");
        assert_eq!(format!("|{rest}"), format!("{settings}\n"), "{config}");
        assert_eq!(record.profile.unwrap().recipe.unwrap()["version"], 7);
        let merged = fs::read_to_string(root.child("target/dist-build/merged.profdata").path());
        assert_eq!(merged.unwrap(), "counts\n");
    }
}

#[test]
fn a_target_without_a_release_archive_needs_a_configuration() {
    Command::new(env!("CARGO_BIN_EXE_xtask-dist"))
        .args(["build", "--target", "triple"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no release archive is for triple"));
}

#[test]
fn a_build_that_did_not_go_as_configured_leaves_no_release_binary() {
    for (config, fault, message) in [
        ("f", "training", "the training failed"),
        ("f", "merge", "a profile was malformed"),
        ("f", "untrained", "the profile counts nothing in pubgrub"),
        ("f", "stale", "the profile does not fit 1 function(s)"),
        ("f", "flags", "expected `-C lto=fat `"),
        ("d", "units", "expected the default codegen units"),
    ] {
        let (root, ended) = build(config, fault);
        ended.failure().stderr(predicate::str::contains(message));
        root.child("target/triple/release/cabin")
            .assert(predicate::path::missing());
    }
}
