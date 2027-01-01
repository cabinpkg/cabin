//! The packaged archive, unpacked and run (`cargo dist-check`): what the
//! release attests and publishes must include the release documents
//! and a binary that reports the workspace version on its own target.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use regex::bytes::Regex;
use vstd::prelude::*;

use crate::build::{Record, digest};

/// The workspace version this tool was built from - the one `cabin` was
/// built from in the same run.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Unpack `archive` beside itself and run the `cabin` inside it, which
/// must be the binary that `record` is of.
///
/// # Errors
///
/// A tag that is not the workspace version, an archive that fails to
/// unpack or match the release documents, or a binary that is not the
/// recorded one, names a crate its notices lack, or does not run and print
/// `cabin <version>`.
pub fn run(
    archive: &Path,
    target: &str,
    record: Option<&Path>,
    ref_name: &str,
    ref_type: &str,
) -> Result<()> {
    if ref_type == "tag" {
        ensure!(
            ref_name == VERSION,
            "tag {ref_name:?} is not the workspace version {VERSION}"
        );
    }
    let windows = cfg!(windows);
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .context("the archive path has no UTF-8 file name")?;
    let Some(package) = name.strip_suffix(if windows { ".zip" } else { ".tar.xz" }) else {
        bail!("{name} is not a packaged archive");
    };

    let unpacked = PathBuf::from(format!("{}.unpacked", archive.display()));
    if unpacked.exists() {
        std::fs::remove_dir_all(&unpacked)
            .with_context(|| format!("removing {}", unpacked.display()))?;
    }
    std::fs::create_dir_all(&unpacked)
        .with_context(|| format!("creating {}", unpacked.display()))?;
    let argv = unpack_argv(archive, &unpacked, windows);
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .with_context(|| format!("running {}", argv[0]))?;
    ensure!(status.success(), "{} failed to unpack {name}", argv[0]);

    let directory = unpacked.join(package);
    check_documents(&directory, &crate::package::documents(target)?)?;
    let binary = directory.join(if windows { "cabin.exe" } else { "cabin" });
    let program = fs::read(&binary).with_context(|| format!("reading {}", binary.display()))?;
    let record: Option<Record> = record
        .map(|path| anyhow::Ok(serde_json::from_slice(&fs::read(path)?)?))
        .transpose()
        .context("reading the build's record")?;
    let digest = digest(&program);
    ensure!(
        is_recorded(
            record.as_ref().map(|record| record.sha256.as_str()),
            &digest
        ),
        "{} has SHA-256 {digest}, which is not in the build's record",
        binary.display()
    );
    if let Some(record) = record {
        println!("build {} with SHA-256 {digest}", record.config);
    }
    let notices = fs::read_to_string(directory.join(crate::package::NOTICES))?;
    check_crates(&program, &notices)?;
    let output = Command::new(&binary)
        .arg("--version")
        .output()
        .with_context(|| format!("running {}", binary.display()))?;
    ensure!(
        output.status.success(),
        "{} --version failed: {}",
        binary.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let printed = String::from_utf8_lossy(&output.stdout);
    let printed = printed.trim_end();
    ensure!(
        printed == format!("cabin {VERSION}"),
        "{} printed {printed:?}, not \"cabin {VERSION}\"",
        binary.display()
    );
    println!("{}: {printed}", binary.display());
    Ok(())
}

/// Compare the unpacked copies against the original checkout and
/// toolchain, independent of the packager's staging directory.
fn check_documents(directory: &Path, sources: &[PathBuf]) -> Result<()> {
    let entries = crate::package::checked_file_count(directory)?;
    for source in sources {
        let path = directory.join(source.file_name().context("missing document name")?);
        let expected = fs::read(source).with_context(|| format!("reading {}", source.display()))?;
        let actual = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        ensure!(
            document_matches(&expected, &actual),
            "{} is empty or differs from {}",
            path.display(),
            source.display()
        );
    }
    // A reused staging directory can also leave unrelated files in the archive.
    ensure!(
        has_only_release_files(entries, sources.len()),
        "unexpected contents in {}",
        directory.display()
    );
    Ok(())
}

#[verus_spec(ok =>
    ensures ok == (expected@.len() > 0 && actual@ =~= expected@),
)]
fn document_matches(expected: &[u8], actual: &[u8]) -> bool {
    !expected.is_empty() && actual == expected
}

/// Whether the packaged binary is the recorded one, by their digests.
/// Without a record there is none to differ from.
#[verus_spec(ok =>
    ensures ok == (recorded is Some ==> recorded->0@ == packaged@),
)]
fn is_recorded(recorded: Option<&str>, packaged: &str) -> bool {
    match recorded {
        Some(recorded) => recorded == packaged,
        None => true,
    }
}

/// Compare the notices' crates, which `cargo tree` lists, with those the
/// program names in the source paths of its panic messages. That finds a
/// crate the list lacks, but does not prove the list complete: a crate
/// without such a message leaves no path. Paths of the standard library's
/// crates have no `src` there; the toolchain's own notices cover them.
///
/// Verus proves [`crate::origins::missing`]. It has no specifications
/// for `regex` and string splitting, which a test covers.
fn check_crates(program: &[u8], notices: &str) -> Result<()> {
    let path = Regex::new(
        r"registry[/\\]src[/\\][^/\\\x00]+[/\\]([A-Za-z0-9_-]+)-(\d+\.\d+\.\d+[^/\\\x00]*)[/\\]",
    )?;
    let named: BTreeSet<_> = path
        .captures_iter(program)
        .map(|path| {
            let part = |group| String::from_utf8_lossy(&path[group]).into_owned();
            format!("{} {}", part(1), part(2))
        })
        .collect();
    ensure!(!named.is_empty(), "the binary names no crate's source path");
    // `name version  license  address`, the lines of the notices' list.
    let listed: Vec<_> = notices
        .lines()
        .filter_map(|line| Some(line.split_once("  ")?.0.to_owned()))
        .collect();
    let named: Vec<_> = named.into_iter().collect();
    let missing = crate::origins::missing(&named, &listed);
    ensure!(
        missing.is_empty(),
        "the binary contains crates that its notices lack: {missing:?}"
    );
    Ok(())
}

/// The documents have distinct names and the binary is checked separately.
#[verus_spec(ok =>
    ensures ok == (entries as int == documents as int + 1),
)]
fn has_only_release_files(entries: usize, documents: usize) -> bool {
    entries > 0 && entries - 1 == documents
}

/// `tar` on Unix. On Windows the `Expand-Archive` of Windows PowerShell 5.1,
/// not the packager's `pwsh`: it is the one that every Windows has.
fn unpack_argv(archive: &Path, into: &Path, windows: bool) -> Vec<String> {
    let (archive, into) = (archive.display().to_string(), into.display().to_string());
    if windows {
        // Neither path may contain `'`, which would end its literal.
        // `package` confines a tag version's characters; the rest of
        // each path is unchecked here and safe because `dist.yml`
        // passes the matrix target, the commit SHA, and its own paths.
        vec![
            "powershell".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
            format!("Expand-Archive -LiteralPath '{archive}' -DestinationPath '{into}'"),
        ]
    } else {
        vec![
            "tar".to_owned(),
            "-xf".to_owned(),
            archive,
            "-C".to_owned(),
            into,
        ]
    }
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::*;

    #[test]
    fn unpacked_documents_must_be_present_nonempty_and_unchanged() {
        let root = assert_fs::TempDir::new().unwrap();
        let source = root.child("NOTICE");
        let directory = root.child("unpacked");
        directory.child("cabin").write_str("binary").unwrap();
        let copy = directory.child("NOTICE");
        let sources = [source.path().to_owned()];
        let check = || check_documents(directory.path(), &sources);

        source.write_str("").unwrap();
        copy.write_str("").unwrap();
        assert!(check().is_err());
        source.write_str("notice").unwrap();
        copy.write_str("modified").unwrap();
        assert!(check().is_err());
        copy.write_str("notice").unwrap();
        check().unwrap();
        directory.child("stale").write_str("extra").unwrap();
        assert!(check().is_err());
        fs::remove_file(copy.path()).unwrap();
        assert!(check().unwrap_err().to_string().contains("NOTICE"));
    }

    #[test]
    fn the_notices_list_every_crate_the_binary_names() {
        let notices = "list:\n\none-two 1.0.2  MIT  address\nthree 0.1.0+4  MIT  address\n";
        let unix = b"\0/home/me/.cargo/registry/src/index.crates.io-1/one-two-1.0.2/src/lib.rs\0";
        let windows = br"C:\cargo\registry\src\index.crates.io-1\three-0.1.0+4\src\lib.rs";
        let std = b"/cargo/registry/25cdd57fae9f0462/gimli-0.34.0/src/lib.rs";
        check_crates(&[&unix[..], windows, std].concat(), notices).unwrap();
        for lacking in ["", "\none-two 1.0.20  MIT\n", "\ntwo 1.0.2  MIT\n"] {
            let error = check_crates(unix, lacking).unwrap_err().to_string();
            assert!(error.contains("one-two 1.0.2"), "{error}");
        }
        assert!(check_crates(std, notices).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_the_original_is_not_a_packaged_copy() {
        let root = assert_fs::TempDir::new().unwrap();
        let source = root.child("NOTICE");
        source.write_str("notice").unwrap();
        let directory = root.child("unpacked");
        directory.child("cabin").write_str("binary").unwrap();
        std::os::unix::fs::symlink(source.path(), directory.child("NOTICE").path()).unwrap();
        assert!(check_documents(directory.path(), &[source.path().to_owned()]).is_err());
    }

    #[test]
    fn a_tag_other_than_the_workspace_version_is_refused_before_unpacking() {
        let err = run(
            Path::new("missing.tar.xz"),
            "",
            None,
            "0.0.0-not-this",
            "tag",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("is not the workspace version"),
            "{err}"
        );
    }
}
