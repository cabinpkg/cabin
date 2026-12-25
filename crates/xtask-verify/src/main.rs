//! `cargo verify`: checks the Verus proofs of every package that opts
//! in, with the pinned Verus release. For the guarded modules in this
//! crate's manifest, match each executable contract to Verus's results.
//! Reviewers still check its strength and decisions in unguarded glue.
//!
//! The release for this host is fetched once into `target/verus/` and
//! checked against its digest.  Arguments go on to Verus, as in
//! `cargo verify --expand-errors`.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use sha2::Digest as _;

#[vstd::prelude::verus_verify]
mod coverage;
mod guard;
mod items;

/// The Verus release.  The workspace's `vstd` requirement is the one
/// this release names, which `--check-toolchain` checks.
const VERUS: &str = "0.2026.12.13.c2ee748";
/// The Rust toolchain that release is built on.
const TOOLCHAIN: &str = "1.100.1";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let metadata = metadata(&root)?;
    let (packages, crates) = verified(&metadata)?;
    ensure!(
        !packages.is_empty(),
        "no package sets `package.metadata.verus.verify`, so Verus would check nothing"
    );
    let base = guard::base(&root)?;
    let required = guard::required(&root, &metadata, base.as_deref())?;
    let target = root.join("target");
    let verus = installed(&target.join("verus"))?;
    let cargo_verus = verus.join(format!("cargo-verus{}", std::env::consts::EXE_SUFFIX));
    // Verus's own toolchain builds the proof, whichever one the
    // workspace pins.
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let verify = |jobs: Option<&str>| {
        Command::new("rustup")
            .args(["run", "--install", TOOLCHAIN])
            .arg(&cargo_verus)
            .args(["verify", "--locked"])
            .args(packages.iter().flat_map(|package| ["--package", package]))
            .args(["--check-toolchain", "--fwd-verus-args-to", "roots"])
            // Outside the trusted module, an assumption is an error.
            .args(["--", "--no-cheating", "--output-json", "--time-expanded"])
            .args(
                args.iter()
                    .filter(|arg| *arg != "--output-json" && *arg != "--time-expanded"),
            )
            // The workspace toolchain's cargo, set by the `cargo run` above this.
            .env_remove("CARGO")
            // Set, it stops cargo from rechecking unchanged crates, which
            // then report nothing.
            .env_remove("VERUS_Z3_PATH")
            .envs(jobs.map(|jobs| ("CARGO_BUILD_JOBS", jobs)))
            .env("CARGO_TARGET_DIR", target.join("verify"))
            .current_dir(&root)
            .stderr(Stdio::inherit())
            .output()
            .context("run cargo-verus through rustup")
    };
    let mut output = verify(None)?;
    // The crates' reports share one stdout, where cargo mixes the lines of
    // compilers that report at the same time.  One compiler at a time takes
    // half as long again, so only an unreadable report pays for that.  Every
    // run rechecks vstd, which cargo always finds changed, and with it the
    // crates that use it, so the repeat reports them again.
    if output.status.success() && guard::reports(&output.stdout).is_err() {
        eprintln!("unreadable Verus reports: checking again, one crate at a time");
        output = verify(Some("1"))?;
    }
    if args
        .iter()
        .any(|arg| arg == "--output-json" || arg == "--time-expanded")
    {
        std::io::stdout().write_all(&output.stdout)?;
    }
    guard::check(&crates, &required, &output)?;
    eprintln!("Verus checked the proofs and all guarded production functions");
    Ok(())
}

fn metadata(root: &Path) -> Result<serde_json::Value> {
    let out = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1", "--locked"])
        .current_dir(root)
        .output()
        .context("run cargo metadata")?;
    ensure!(out.status.success(), "cargo metadata failed");
    serde_json::from_slice(&out.stdout).context("parse cargo metadata")
}

/// The packages of `cargo metadata`'s answer that set
/// `package.metadata.verus.verify`, and the crate that holds the proofs
/// of each: its first target, the library if it has one.  A program of
/// the same crate name must hold no proofs, since a report about it
/// could pass for the library's.  `cargo verus` builds any other package
/// without checking it, so one that depends on `vstd`, which this
/// workspace takes `verus!` from, is refused: its proofs would pass
/// unread.
fn verified(metadata: &serde_json::Value) -> Result<(Vec<String>, Vec<String>)> {
    let (mut packages, mut crates) = (Vec::new(), Vec::new());
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let name = package["name"].as_str().context("a package has no name")?;
        if package["metadata"]["verus"]["verify"] == true {
            packages.push(name.to_owned());
            let target = package["targets"][0]["name"].as_str();
            crates.push(target.context("a package has no target")?.replace('-', "_"));
        } else {
            let mut dependencies = package["dependencies"].as_array().into_iter().flatten();
            ensure!(
                dependencies.all(|dependency| dependency["name"] != "vstd"),
                "`{name}` depends on `vstd` without `package.metadata.verus.verify = true`, so Verus would not check it"
            );
        }
    }
    Ok((packages, crates))
}

/// This host's release asset and its SHA-256, as the release lists them.
fn release() -> Result<(&'static str, &'static str)> {
    use std::env::consts::{ARCH, OS};
    Ok(match (OS, ARCH) {
        ("linux", "x86_64") => (
            "x86-linux",
            "89abcab3d7c28414c3f6b8a438e67a5d1f45d4432e67a6f565130be60d76e865",
        ),
        ("linux", "aarch64") => (
            "arm64-linux",
            "5911851bd2a2083bf4072359f14d06c57f92c31ab17237f6e75506f3d4dfc5ac",
        ),
        ("macos", "x86_64") => (
            "x86-macos",
            "70042d176161d91590d1fc5ba785dcc510ae02ffeec040948108c99a96d2c4ef",
        ),
        ("macos", "aarch64") => (
            "arm64-macos",
            "cd4dadc450ecead8bc9b52a7e14f8da43d9d38d4fc57f157a23fc06a08afa6e3",
        ),
        ("windows", "x86_64") => (
            "x86-win",
            "71f396cb014bce5a5dbe5cc90e23ad04974131c6d4e3560389dab24e2e3e35d1",
        ),
        ("windows", "aarch64") => (
            "arm64-win",
            "c4637739e21106e192ebb88d8f3eb8544b9930ca2621b1698a041a1872f0d32a",
        ),
        _ => bail!("Verus {VERUS} has no release for {OS} on {ARCH}"),
    })
}

/// The pinned release's directory under `cache`, fetched if absent.
fn installed(cache: &Path) -> Result<PathBuf> {
    let (platform, sha256) = release()?;
    let home = cache.join(VERUS);
    let verus = home.join(format!("verus-{platform}"));
    if home.is_dir() {
        return Ok(verus);
    }
    let url = format!(
        "https://github.com/verus-lang/verus/releases/download/release/{VERUS}/verus-{VERUS}-{platform}.zip"
    );
    let mut archive = Vec::new();
    ureq::AgentBuilder::new()
        .timeout(Duration::from_mins(10))
        .build()
        .get(&url)
        .call()
        .with_context(|| format!("fetch {url}"))?
        .into_reader()
        .read_to_end(&mut archive)
        .with_context(|| format!("read {url}"))?;
    let found = cabin_core::hash::hex_digest(&sha2::Sha256::digest(&archive));
    ensure!(found == sha256, "{url} has SHA-256 {found}, not {sha256}");
    // Unpacked beside its place and renamed there, so `home` is never
    // a release cut short.
    std::fs::create_dir_all(cache).with_context(|| format!("create {}", cache.display()))?;
    let unpacked = tempfile::tempdir_in(cache).context("create a directory to unpack into")?;
    zip::ZipArchive::new(std::io::Cursor::new(archive))
        .and_then(|mut archive| archive.extract(unpacked.path()))
        .with_context(|| format!("unpack {url}"))?;
    std::fs::rename(unpacked.keep(), &home)
        .with_context(|| format!("move to {}", home.display()))?;
    Ok(verus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_with_proofs_that_does_not_opt_in_is_refused() {
        let package = |name: &str, dependency: &str, verify: bool| {
            serde_json::json!({
                "name": name,
                "dependencies": [{ "name": dependency }],
                "targets": [{ "name": format!("{name}-crate") }],
                "metadata": { "verus": { "verify": verify } },
            })
        };
        let plain = serde_json::json!({ "name": "plain", "dependencies": [], "metadata": null });
        let checked = package("checked", "vstd", true);
        let metadata = serde_json::json!({ "packages": [plain, checked] });
        let (packages, crates) = verified(&metadata).unwrap();
        assert_eq!(packages, ["checked"]);
        assert_eq!(crates, ["checked_crate"]);

        let unread = package("unread", "vstd", false);
        let metadata = serde_json::json!({ "packages": [plain, checked, unread] });
        let refusal = verified(&metadata).unwrap_err().to_string();
        assert!(refusal.contains("`unread`"), "{refusal}");
    }
}
