//! The third-party notices of one release target's binary, from the
//! crates `Cargo.lock` links into it and the license files those crates
//! ship. `bundled-notices.txt` adds what no license file states: code
//! copied into a crate, and crates that ship no license file.
//!
//! A new dependency needs no edit here unless it fails the build:
//! under a license not in `ACCEPTED`, without a license file, or with
//! a native library of its own, whose terms the crate's metadata does
//! not have to mention.
//!
//! Verus has no specifications for `spdx`, `serde_json` and file names,
//! which every decision here reads, so tests cover them instead.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// Licenses whose terms the archive meets, in order of preference.
/// `LICENSE` is the text of the first.
const ACCEPTED: [&str; 8] = [
    "Apache-2.0",
    "MIT",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "CDLA-Permissive-2.0",
    "MPL-2.0",
];

const TARGETS: [&str; 5] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

/// Crates that compile or link a native library. Each one's sources were
/// read for terms, which [`BUNDLED`] holds.
const NATIVE: [&str; 1] = ["ring"];

/// The workspace this tool was built from.
const WORKSPACE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");

const BUNDLED: &str = include_str!("bundled-notices.txt");

const INTRODUCTION: &str = "\
Cabin CLI third-party notices
=============================

These notices cover the crates linked into this archive's binary. A
compiler can omit unused code. The last sections cover code copied into
crates, some of which only other archives use. See LICENSE for the
Apache License, Version 2.0, and COPYRIGHT-library.html for the Rust
standard library and its dependencies.

Each line names a crate, its version, the license used for it, and the
address of its unmodified source code.

";

/// Generate the notices of every release target, on any host, so that
/// the pull request adding a dependency fails and not the release build.
///
/// # Errors
///
/// Cargo failing, a linked crate the module documentation rules out, or
/// one with a statement of origin that nobody has read
/// (`crate::origins`); `accept_origins` records those as read.
pub fn check(accept_origins: bool) -> Result<()> {
    let mut crates = BTreeMap::new();
    for target in TARGETS {
        let linked = linked_packages(target)?;
        render(&linked).with_context(|| format!("the notices for {target}"))?;
        crates.extend(linked.into_iter().map(|package| (id(&package), package)));
    }
    crate::origins::check(crates.values(), accept_origins)
}

/// The notices for `target`'s binary.
///
/// # Errors
///
/// Cargo failing, or a linked crate the module documentation rules out.
pub(crate) fn notices(target: &str) -> Result<String> {
    render(&linked_packages(target)?)
}

/// The metadata of every crate from a registry that `target`'s binary links.
fn linked_packages(target: &str) -> Result<Vec<Value>> {
    let mut metadata: Value = serde_json::from_str(&cargo(&[
        "metadata",
        "--format-version=1",
        "--filter-platform",
        target,
    ])?)?;
    let Value::Array(packages) = metadata["packages"].take() else {
        bail!("cargo metadata lists no packages");
    };
    let mut packages: BTreeMap<_, _> = packages
        .into_iter()
        .map(|package| (id(&package), package))
        .collect();
    let mut linked_packages = Vec::new();
    for linked in linked(target)? {
        let package = packages
            .remove(&linked)
            .with_context(|| format!("cargo metadata does not list {linked}"))?;
        if !package["source"].is_null() {
            linked_packages.push(package);
        }
    }
    Ok(linked_packages)
}

fn render(packages: &[Value]) -> Result<String> {
    let mut list = String::new();
    let mut texts = BTreeMap::<String, BTreeSet<String>>::new();
    let mut native = BTreeSet::new();
    for package in packages {
        let linked = id(package);
        let name = package["name"].as_str().unwrap_or_default();
        let version = package["version"].as_str().unwrap_or_default();
        let license = license(package["license"].as_str().unwrap_or_default())
            .with_context(|| format!("the license of {linked}"))?;
        writeln!(
            list,
            "{linked}  {license}  https://static.crates.io/crates/{name}/{name}-{version}.crate"
        )?;
        if is_native(package) {
            native.insert(name);
        }
        let manifest = Path::new(package["manifest_path"].as_str().unwrap_or_default());
        let directory = manifest.parent().context("no crate directory")?;
        let mut files = files(directory, &["NOTICE"])?;
        if license != ACCEPTED[0] {
            let texts = license_files(directory, &license)?;
            ensure!(
                !texts.is_empty() || describes(BUNDLED, name),
                "{linked} ships no license file: add its terms to bundled-notices.txt"
            );
            files.extend(texts);
        }
        for file in files {
            let bytes = std::fs::read(&file).with_context(|| file.display().to_string())?;
            let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            let users = texts.entry(text.trim_matches('\n').to_owned()).or_default();
            users.insert(linked.clone());
        }
    }
    ensure!(
        native.iter().eq(&NATIVE),
        "crates with native code are {native:?}, not {NATIVE:?}: read the sources of a new one for \
         its terms, update bundled-notices.txt, then the list"
    );

    let mut sections: Vec<_> = texts
        .into_iter()
        .map(|(text, users)| (users.into_iter().collect::<Vec<_>>().join(", "), text))
        .collect();
    sections.sort();
    let mut notices = format!("{INTRODUCTION}{list}\n");
    for (title, text) in sections {
        write!(
            notices,
            "{title}\n{}\n\n{text}\n\n",
            "-".repeat(title.len())
        )?;
    }
    notices.push_str(BUNDLED);
    Ok(notices)
}

fn cargo(arguments: &[&str]) -> Result<String> {
    let output = Command::new("cargo")
        .args(arguments)
        .args(["--locked", "--manifest-path", WORKSPACE])
        .output()
        .with_context(|| format!("running cargo {}", arguments[0]))?;
    ensure!(
        output.status.success(),
        "cargo {} failed: {}",
        arguments[0],
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// `name version` of every crate linked into the default build.
fn linked(target: &str) -> Result<BTreeSet<String>> {
    let tree = cargo(&[
        "tree",
        "--package=cabinpkg",
        "--target",
        target,
        "--edges=normal,no-proc-macro",
        "--prefix=none",
        "--format={p}",
    ])?;
    Ok(tree
        .lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            let (name, version) = (words.next()?, words.next()?);
            Some(format!("{name} {}", version.strip_prefix('v')?))
        })
        .collect())
}

fn id(package: &Value) -> String {
    let field = |name: &str| package[name].as_str().unwrap_or_default();
    format!("{} {}", field("name"), field("version"))
}

/// The first accepted license that suffices alone, or the whole
/// expression when it asks for several accepted ones together.
fn license(expression: &str) -> Result<String> {
    let parsed = spdx::Expression::parse_mode(expression, spdx::ParseMode::LAX)?;
    let allows = |accepted: &[&str]| {
        parsed.evaluate(|requirement| {
            let id = requirement.license.id().map(|id| id.name);
            requirement.addition.is_none() && id.is_some_and(|id| accepted.contains(&id))
        })
    };
    if let Some(license) = ACCEPTED.iter().find(|license| allows(&[**license])) {
        return Ok((*license).to_owned());
    }
    if !allows(&ACCEPTED) {
        bail!("{expression:?} is not covered by the accepted licenses {ACCEPTED:?}");
    }
    Ok(expression.to_owned())
}

fn is_native(package: &Value) -> bool {
    let mut dependencies = package["dependencies"].as_array().into_iter().flatten();
    !package["links"].is_null()
        || dependencies.any(|dependency| {
            dependency["kind"] == "build"
                && ["cc", "cmake", "pkg-config"]
                    .iter()
                    .any(|name| dependency["name"] == *name)
        })
}

/// The crate's license files. Of several files that name their license,
/// such as `LICENSE-MIT`, only the chosen one's counts.
fn license_files(directory: &Path, license: &str) -> Result<Vec<PathBuf>> {
    let mut licenses = files(directory, &["LICEN", "COPYING", "COPYRIGHT"])?;
    if ACCEPTED.contains(&license) {
        let family = license.split('-').next().unwrap_or_default();
        let named = files(directory, &[&format!("LICENSE-{family}")])?;
        if !named.is_empty() {
            licenses = named;
        }
    }
    Ok(licenses)
}

/// The files of `directory` whose name starts with a prefix, in any case.
fn files(directory: &Path, prefixes: &[&str]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let name = entry?.file_name();
        let upper = name.to_string_lossy().to_uppercase();
        if prefixes
            .iter()
            .any(|prefix| upper.starts_with(&prefix.to_uppercase()))
        {
            files.push(directory.join(name));
        }
    }
    files.sort();
    Ok(files)
}

/// Whether a section of `bundled` holds the crate's own terms: its title
/// lists crate names only.
fn describes(bundled: &str, name: &str) -> bool {
    let lines: Vec<_> = bundled.lines().collect();
    lines
        .windows(2)
        .any(|pair| pair[1].starts_with("---") && pair[0].split(", ").any(|title| title == name))
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::*;

    #[test]
    fn the_license_is_an_accepted_one_that_suffices() {
        for (expression, chosen) in [
            ("MIT OR Apache-2.0", "Apache-2.0"),
            ("Unlicense/MIT", "MIT"),
            ("LGPL-3.0-or-later OR MPL-2.0", "MPL-2.0"),
            ("Apache-2.0 AND ISC", "Apache-2.0 AND ISC"),
        ] {
            assert_eq!(license(expression).unwrap(), chosen);
        }
        for refused in [
            "",
            "GPL-2.0-only",
            "MIT AND AFL-2.1",
            "Apache-2.0 WITH LLVM-exception",
        ] {
            assert!(license(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_crate_directory_yields_every_text_the_license_needs() {
        let directory = assert_fs::TempDir::new().unwrap();
        for name in [
            "COPYING",
            "LICENSE-APACHE",
            "LICENSE-MIT",
            "UNLICENSE",
            "notice.txt",
        ] {
            directory.child(name).touch().unwrap();
        }
        let names = |files: Result<Vec<PathBuf>>| -> Vec<_> {
            let files = files.unwrap();
            files
                .iter()
                .map(|file| file.file_name().unwrap().to_owned())
                .collect()
        };
        assert_eq!(names(files(directory.path(), &["NOTICE"])), ["notice.txt"]);
        assert_eq!(
            names(license_files(directory.path(), "MIT")),
            ["LICENSE-MIT"]
        );
        for license in ["ISC", "Apache-2.0 AND ISC"] {
            assert_eq!(
                names(license_files(directory.path(), license)),
                ["COPYING", "LICENSE-APACHE", "LICENSE-MIT"],
                "{license}"
            );
        }
    }

    #[test]
    fn only_a_title_of_crate_names_stands_in_for_a_license_file() {
        let bundled = "one, two\n--------\n\ntext\n\ntable in three\n--------------\n";
        assert!(describes(bundled, "one") && describes(bundled, "two"));
        assert!(!describes(bundled, "three") && !describes(bundled, "text"));
    }
}
