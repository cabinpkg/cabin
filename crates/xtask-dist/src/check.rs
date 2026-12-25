//! The packaged archive, unpacked and run (`cargo dist-check`): what the
//! release attests and publishes must include the release documents
//! and a binary that reports the workspace version on its own target.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use vstd::prelude::*;

/// The workspace version this tool was built from - the one `cabin` was
/// built from in the same run.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Unpack `archive` beside itself and run the `cabin` inside it.
///
/// # Errors
///
/// A tag that is not the workspace version, an archive that fails to
/// unpack or match the release documents, or a binary that does not
/// run and print `cabin <version>`.
pub fn run(archive: &Path, target: &str, ref_name: &str, ref_type: &str) -> Result<()> {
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
        let err = run(Path::new("missing.tar.xz"), "", "0.0.0-not-this", "tag").unwrap_err();
        assert!(
            err.to_string().contains("is not the workspace version"),
            "{err}"
        );
    }
}
