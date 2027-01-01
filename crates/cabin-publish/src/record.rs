//! The record `cabin publish --dry-run --record` leaves of what it
//! verified, and the check `cabin publish --verified` makes against it
//! before it uploads without building anything.
//!
//! Verification runs code the publisher did not write - a build
//! script, a port's consumer tests - and that code can read any
//! credential the process can.  So a job without a publish credential
//! verifies and writes this record, and a job with one stages the same
//! packages again from its own checkout and uploads them only when the
//! record lists each with exactly what it has just staged.  The code
//! that job ran could have written the record too, so it never changes
//! a byte of an upload, and shows that verification passed only as far
//! as that job is trusted.  None of its text reaches the upload's log.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cabin_core::Checksum;
use cabin_package::StagedPackage;
use serde::{Deserialize, Serialize};

use crate::PublishError;

/// What one `cabin publish --dry-run` verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationRecord {
    /// The version of Cabin that verified.
    pub cabin: String,
    /// `<os>-<arch>` of the machine that verified, in Rust's
    /// `std::env::consts` names.
    pub host: String,
    /// The GitHub Actions run that verified, when one did.
    pub ci: Option<CiRun>,
    /// Each package verified, keyed `<name> <version>`.
    pub packages: BTreeMap<String, VerifiedPackage>,
}

/// A GitHub Actions run, as its runner describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiRun {
    pub repository: String,
    pub commit: String,
    pub run: String,
    /// Recorded, not compared: an upload job re-run after a failure is
    /// a later attempt of the run whose verification it uses.
    pub attempt: String,
}

/// What was verified of one package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedPackage {
    /// The checksum of its archive.
    pub archive: Checksum,
    /// The checksum of its canonical metadata document.
    pub metadata: Checksum,
    /// For a port, the checksum of the upstream archive its recipe pins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Checksum>,
    /// The [`tree_digest`] of the consumer tests that verified it, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<Checksum>,
    /// The registry index its dependencies were read from, a URL or a
    /// local path; none when only the packages of the invocation were.
    pub index: Option<String>,
    /// What the build that verified it was.  An upload builds nothing,
    /// so it has none and checks none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built: Option<Built>,
}

/// What the builds that verified one package were.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    /// Each distinct toolchain among them: the kind, version and target
    /// of its compilers and archiver.
    pub toolchains: Vec<serde_json::Value>,
    /// The features of the package they enabled.
    pub features: BTreeSet<String>,
    /// The checksum of each other archive they read, from the registry
    /// or from the batch, keyed `<name> <version>`.
    pub dependencies: BTreeMap<String, String>,
    /// The [`tree_digest`] of the source tree its consumer tests built;
    /// for a port, rebuilt from its recipe or the cache's copy of that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<Checksum>,
}

impl VerifiedPackage {
    /// `staged`, with the digest of the consumer tests that verify it,
    /// read from `index`.
    ///
    /// # Errors
    /// The metadata of `staged` does not render.
    pub fn of(
        staged: &StagedPackage,
        tests: Option<Checksum>,
        index: Option<String>,
    ) -> Result<Self, PublishError> {
        let metadata = cabin_package::metadata::render_canonical_json(&staged.metadata)?;
        Ok(Self {
            archive: staged.checksum.clone(),
            metadata: Checksum::of_bytes(metadata.as_bytes()),
            upstream: staged
                .metadata
                .upstream
                .as_ref()
                .map(|upstream| upstream.checksum().clone()),
            tests,
            index,
            built: None,
        })
    }
}

/// The key of `staged` in [`VerificationRecord::packages`].
#[must_use]
pub fn record_key(staged: &StagedPackage) -> String {
    format!("{} {}", staged.name.as_str(), staged.version)
}

impl VerificationRecord {
    /// A record of `packages`, verified by this Cabin on this machine
    /// in the run `ci`.
    #[must_use]
    pub fn new(ci: Option<CiRun>, packages: BTreeMap<String, VerifiedPackage>) -> Self {
        Self {
            cabin: env!("CARGO_PKG_VERSION").to_owned(),
            host: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            ci,
            packages,
        }
    }

    /// # Errors
    /// `path` cannot be read or holds no record.
    pub fn read(path: &Path) -> Result<Self, PublishError> {
        let text = fs::read_to_string(path).map_err(|source| PublishError::RecordIo {
            path: path.display().to_string(),
            source,
        })?;
        serde_json::from_str(&text).map_err(|error| PublishError::RecordFormat {
            path: path.display().to_string(),
            line: error.line(),
            column: error.column(),
        })
    }

    /// # Errors
    /// `path` cannot be written.
    ///
    /// # Panics
    /// Never: a record always serializes.
    pub fn write(&self, path: &Path) -> Result<(), PublishError> {
        let mut text = serde_json::to_string_pretty(self).expect("a record serializes");
        text.push('\n');
        fs::write(path, text).map_err(|source| PublishError::RecordIo {
            path: path.display().to_string(),
            source,
        })
    }

    /// Refuse unless this record is of this Cabin and of the run `ci`,
    /// and lists `key` as exactly `package`, whatever built it.
    ///
    /// # Errors
    /// [`PublishError::RecordOfAnotherCabin`],
    /// [`PublishError::RecordOfAnotherRun`],
    /// [`PublishError::RecordLacks`] and
    /// [`PublishError::RecordDiffers`].
    pub fn vouch_for(
        &self,
        ci: Option<&CiRun>,
        key: &str,
        package: &VerifiedPackage,
    ) -> Result<(), PublishError> {
        if self.cabin != env!("CARGO_PKG_VERSION") {
            return Err(PublishError::RecordOfAnotherCabin);
        }
        if identity(self.ci.as_ref()) != identity(ci) {
            return Err(PublishError::RecordOfAnotherRun {
                current: describe(ci),
            });
        }
        let Some(recorded) = self.packages.get(key) else {
            return Err(PublishError::RecordLacks {
                package: key.to_owned(),
            });
        };
        let checksum = |checksum: Option<&Checksum>| checksum.map(ToString::to_string);
        for (what, recorded, staged) in [
            (
                "archive",
                checksum(Some(&recorded.archive)),
                checksum(Some(&package.archive)),
            ),
            (
                "metadata",
                checksum(Some(&recorded.metadata)),
                checksum(Some(&package.metadata)),
            ),
            (
                "upstream archive",
                checksum(recorded.upstream.as_ref()),
                checksum(package.upstream.as_ref()),
            ),
            (
                "consumer tests",
                checksum(recorded.tests.as_ref()),
                checksum(package.tests.as_ref()),
            ),
            (
                "dependency index",
                recorded.index.clone(),
                package.index.clone(),
            ),
        ] {
            if recorded != staged {
                return Err(PublishError::RecordDiffers {
                    package: key.to_owned(),
                    what,
                    staged: staged.unwrap_or_else(|| "none".to_owned()),
                });
            }
        }
        Ok(())
    }
}

fn identity(ci: Option<&CiRun>) -> Option<(&str, &str, &str)> {
    ci.map(|ci| (ci.repository.as_str(), ci.commit.as_str(), ci.run.as_str()))
}

fn describe(ci: Option<&CiRun>) -> String {
    ci.map_or_else(
        || "run outside GitHub Actions".to_owned(),
        |ci| {
            format!(
                "GitHub Actions run {} of {} at {}",
                ci.run, ci.repository, ci.commit
            )
        },
    )
}

/// The digest of the files under `dir`: the SHA-256 of, for each file
/// in byte order of its `/`-separated path below `dir`, that path, a
/// NUL byte, the file's `sha256:<hex>` checksum and a newline.  A
/// symbolic link counts as the file it points to; a missing `dir` holds
/// no files.
///
/// # Errors
/// A file that cannot be read, or a name that is not UTF-8.
pub fn tree_digest(dir: &Path) -> io::Result<Checksum> {
    let mut files = Vec::new();
    match fs::metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        _ => collect(dir, "", &mut files)?,
    }
    files.sort();
    let mut text = Vec::new();
    for (relative, path) in files {
        let checksum = Checksum::of_reader(fs::File::open(&path)?)?;
        text.extend_from_slice(relative.as_bytes());
        text.push(0);
        text.extend_from_slice(checksum.as_str().as_bytes());
        text.push(b'\n');
    }
    Ok(Checksum::of_bytes(&text))
}

fn collect(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|name| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} has a name that is not UTF-8", dir.join(name).display()),
            )
        })?;
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if entry.file_type()?.is_dir() {
            collect(&entry.path(), &relative, files)?;
        } else {
            files.push((relative, entry.path()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_vouches_only_for_what_it_lists_in_the_same_run() {
        let run = |run: &str, attempt: &str| CiRun {
            repository: "acme/ports".to_owned(),
            commit: "0123abcd".to_owned(),
            run: run.to_owned(),
            attempt: attempt.to_owned(),
        };
        let package = VerifiedPackage {
            archive: Checksum::of_bytes(b"archive"),
            metadata: Checksum::of_bytes(b"metadata"),
            upstream: None,
            tests: None,
            index: Some("https://registry.invalid".to_owned()),
            built: None,
        };
        // What built it is recorded, and nothing an upload can check.
        let recorded = VerifiedPackage {
            built: Some(Built {
                features: BTreeSet::from(["fast".to_owned()]),
                ..Built::default()
            }),
            ..package.clone()
        };
        let record = VerificationRecord::new(
            Some(run("7", "1")),
            BTreeMap::from([("acme/a 1.0.0".to_owned(), recorded)]),
        );
        let vouch = |ci: Option<&CiRun>, key: &str, package: &VerifiedPackage| {
            record.vouch_for(ci, key, package)
        };
        vouch(Some(&run("7", "2")), "acme/a 1.0.0", &package).unwrap();
        let older = VerificationRecord {
            cabin: "0.0.1".to_owned(),
            ..record.clone()
        };
        assert!(matches!(
            older.vouch_for(Some(&run("7", "1")), "acme/a 1.0.0", &package),
            Err(PublishError::RecordOfAnotherCabin)
        ));
        let fork = CiRun {
            repository: "fork/ports".to_owned(),
            ..run("7", "1")
        };
        let other_commit = CiRun {
            commit: "89abcdef".to_owned(),
            ..run("7", "1")
        };
        for ci in [None, Some(&run("8", "1")), Some(&fork), Some(&other_commit)] {
            assert!(matches!(
                vouch(ci, "acme/a 1.0.0", &package),
                Err(PublishError::RecordOfAnotherRun { .. })
            ));
        }
        assert!(matches!(
            vouch(Some(&run("7", "1")), "acme/a 1.0.1", &package),
            Err(PublishError::RecordLacks { .. })
        ));
        let other = Checksum::of_bytes(b"other");
        for (what, changed) in [
            (
                "archive",
                VerifiedPackage {
                    archive: other.clone(),
                    ..package.clone()
                },
            ),
            (
                "metadata",
                VerifiedPackage {
                    metadata: other.clone(),
                    ..package.clone()
                },
            ),
            (
                "upstream archive",
                VerifiedPackage {
                    upstream: Some(other.clone()),
                    ..package.clone()
                },
            ),
            (
                "consumer tests",
                VerifiedPackage {
                    tests: Some(other.clone()),
                    ..package.clone()
                },
            ),
            (
                "dependency index",
                VerifiedPackage {
                    index: None,
                    ..package.clone()
                },
            ),
        ] {
            match vouch(Some(&run("7", "1")), "acme/a 1.0.0", &changed) {
                Err(PublishError::RecordDiffers { what: found, .. }) => assert_eq!(found, what),
                other => panic!("{what}: {other:?}"),
            }
        }
    }

    #[test]
    fn no_text_of_a_record_reaches_a_refusal() {
        let command = "\n##[set-output name=x]y\n::stop-commands::z";
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("record.json");
        let json = format!("{{{command:?}: 0}}");
        let parsed = serde_json::from_str::<VerificationRecord>(&json).unwrap_err();
        assert!(parsed.to_string().contains("##["), "serde quotes the field");
        fs::write(&path, json).unwrap();
        let mut refusals = vec![VerificationRecord::read(&path).unwrap_err()];
        let package = VerifiedPackage {
            archive: Checksum::of_bytes(b"archive"),
            metadata: Checksum::of_bytes(b"metadata"),
            upstream: None,
            tests: None,
            index: Some(command.to_owned()),
            built: None,
        };
        let ci = CiRun {
            repository: command.to_owned(),
            commit: command.to_owned(),
            run: command.to_owned(),
            attempt: command.to_owned(),
        };
        let mut record = VerificationRecord::new(
            Some(ci),
            BTreeMap::from([("acme/a 1.0.0".to_owned(), package.clone())]),
        );
        let here = VerifiedPackage {
            index: Some("https://registry.invalid".to_owned()),
            ..package
        };
        refusals.push(record.vouch_for(None, "acme/a 1.0.0", &here).unwrap_err());
        record.ci = None;
        refusals.push(record.vouch_for(None, "acme/a 1.0.0", &here).unwrap_err());
        record.cabin = command.to_owned();
        refusals.push(record.vouch_for(None, "acme/a 1.0.0", &here).unwrap_err());
        for refusal in refusals {
            let mut text = refusal.to_string();
            let mut source = std::error::Error::source(&refusal);
            while let Some(error) = source {
                text.push_str(&error.to_string());
                source = error.source();
            }
            assert!(!text.contains("##[") && !text.contains("::stop"), "{text}");
        }
    }

    #[test]
    fn the_tree_digest_covers_every_path_and_byte_and_nothing_else() {
        let dir = assert_fs::TempDir::new().unwrap();
        let digest = || tree_digest(dir.path()).unwrap();
        let empty = digest();
        assert_eq!(tree_digest(&dir.path().join("absent")).unwrap(), empty);

        fs::create_dir_all(dir.path().join("a")).unwrap();
        assert_eq!(digest(), empty, "an empty directory holds no files");
        fs::write(dir.path().join("a/x"), "1").unwrap();
        fs::write(dir.path().join("a-b"), "2").unwrap();
        let first = digest();
        let line =
            |path: &str, bytes: &str| format!("{path}\0{}\n", Checksum::of_bytes(bytes.as_bytes()));
        assert_eq!(
            first,
            Checksum::of_bytes((line("a-b", "2") + &line("a/x", "1")).as_bytes()),
            "one line per file, in byte order of the paths"
        );

        fs::write(dir.path().join("a/x"), "3").unwrap();
        let changed = digest();
        assert_ne!(changed, first, "the bytes count");

        fs::rename(dir.path().join("a/x"), dir.path().join("a/y")).unwrap();
        assert_ne!(digest(), changed, "the paths count");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_the_tree_digest_cannot_name_is_not_left_out() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = assert_fs::TempDir::new().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"odd-\xff");
        if fs::write(dir.path().join("a").join(odd), "").is_err() {
            eprintln!("skipping: this file system refuses names that are not UTF-8");
            return;
        }
        tree_digest(dir.path()).unwrap_err();
    }

    #[test]
    fn a_record_that_cannot_be_read_or_written_is_an_error_that_names_it() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path();
        let record = VerificationRecord::new(None, BTreeMap::new());
        for failed in [
            record.write(path).unwrap_err(),
            VerificationRecord::read(path).unwrap_err(),
        ] {
            let PublishError::RecordIo { path: named, .. } = failed else {
                panic!("{failed:?}");
            };
            assert_eq!(named, path.display().to_string());
        }
    }

    /// The document as `cabin package` writes it, not the archive.
    #[test]
    fn a_verified_package_has_the_checksums_of_its_archive_and_its_document() {
        let dir = assert_fs::TempDir::new().unwrap();
        let manifest = dir.path().join("cabin.toml");
        let text = "[package]\nname = \"acme/a\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\n";
        fs::write(&manifest, text).unwrap();
        let workspace = cabin_core::WorkspaceDependencies::new();
        let staged = crate::stage_for_publish(&manifest, None, None, &workspace).unwrap();
        let output = dir.path().join("output");
        let written = cabin_package::write_staged(&staged, &output).unwrap();

        let tests = Some(Checksum::of_bytes(b"tests"));
        let index = Some("https://registry.invalid".to_owned());
        let package = VerifiedPackage::of(&staged, tests.clone(), index.clone()).unwrap();
        let of = |path: &Path| Checksum::of_bytes(&fs::read(path).unwrap());
        assert_eq!(package.archive, of(&written.archive_path));
        assert_eq!(package.metadata, of(&written.metadata_path));
        assert_eq!((package.tests, package.index), (tests, index));
        assert_eq!((package.upstream, package.built), (None, None));
    }
}
