use std::fs;
use std::path::{Path, PathBuf};

use cabin_package::{PackageMetadata, StagedPackage};

use crate::atomic::atomically_write;
use crate::error::RegistryError;
use crate::index::{PackageIndex, insert_version, read_optional, render};
use crate::layout::FileRegistry;
use crate::lock::RegistryLock;

/// Inputs accepted by [`publish_to_registry`] and
/// [`validate_publish`].
#[derive(Debug, Clone)]
pub struct RegistryPublishRequest<'a> {
    pub registry_dir: &'a Path,
    pub staged: &'a StagedPackage,
    /// The `--new-revision` opt-in: allow different bytes for an
    /// already-published version to land as a new packaging revision
    /// of it.  Without it such a publish fails with a diagnostic
    /// explaining the revision mechanism, so a forgotten version
    /// bump can never respin a version by accident.
    pub new_revision: bool,
}

/// What [`publish_to_registry`] (and its dry-run sibling) decided
/// happened.
///
/// `registry_modified` is `true` only when [`publish_to_registry`]
/// wrote bytes; [`validate_publish`] always returns `false`
/// here.  `no_op` reports a byte-identical republication that mapped
/// onto the already-recorded revision.
#[derive(Debug, Clone)]
pub struct RegistryPublishOutcome {
    pub registry_dir: PathBuf,
    pub package_index_path: PathBuf,
    pub artifact_path: PathBuf,
    pub registry_modified: bool,
    pub registry_initialized: bool,
    pub source_path: String,
    pub checksum: cabin_core::Checksum,
    /// The packaging revision of the archive: the leading hex digits of
    /// `checksum`.
    pub revision: String,
    pub no_op: bool,
}

/// Mutate the file registry: place the artifact, then update the
/// per-package index file.  Each write is an atomic rename.  If the
/// index write fails, the just-placed artifact is removed.  A crash
/// between the two renames, or a failed removal, leaves an artifact
/// the index does not record; repeating the publish then fails with
/// [`RegistryError::OrphanedArtifact`] until the file is removed.
///
/// # Errors
/// Returns [`RegistryError::Io`] if the registry directory
/// cannot be created, and [`RegistryError::Locked`] if another process
/// holds the lock.  Once locked, propagates every error from the write
/// path, including registry initialization
/// ([`RegistryError::InvalidConfig`], [`RegistryError::ConfigJson`],
/// [`RegistryError::Json`]), the revision rules
/// ([`RegistryError::NewRevisionRequiresOptIn`],
/// [`RegistryError::RevisionCollision`]),
/// [`RegistryError::OrphanedArtifact`], index parse/render failures,
/// [`RegistryError::Io`] from the atomic writes, and
/// [`RegistryError::PublishRollback`] when the index write fails and
/// removing the just-placed artifact fails too.
pub fn publish_to_registry(
    request: &RegistryPublishRequest<'_>,
) -> Result<RegistryPublishOutcome, RegistryError> {
    let _lock = RegistryLock::acquire(request.registry_dir)?;
    publish_locked(request)
}

/// Read-only counterpart to [`publish_to_registry`]: validate every
/// pre-write check (registry config, package-index name, revision
/// rules, orphaned artifact) without writing anything.
///
/// # Errors
/// Propagates the registry-open errors of
/// [`FileRegistry::inspect`], and propagates the pre-write checks
/// (`plan_publish`): [`RegistryError::NewRevisionRequiresOptIn`],
/// [`RegistryError::RevisionCollision`],
/// [`RegistryError::OrphanedArtifact`],
/// [`RegistryError::PackageIndexInvalid`] for metadata without a
/// license, and the errors of reading the existing index.
pub fn validate_publish(
    request: &RegistryPublishRequest<'_>,
) -> Result<RegistryPublishOutcome, RegistryError> {
    let registry = FileRegistry::inspect(request.registry_dir)?;
    let metadata = staged_metadata_for_registry(&registry, request.staged);
    plan_publish(&registry, request, &metadata).map(|plan| plan.outcome)
}

fn publish_locked(
    request: &RegistryPublishRequest<'_>,
) -> Result<RegistryPublishOutcome, RegistryError> {
    let registry = FileRegistry::inspect(request.registry_dir)?;
    registry.refuse_symlinks_below(&registry.packages_dir())?;
    registry.refuse_symlinks_below(&registry.archives_dir())?;
    registry.initialize()?;
    let metadata = staged_metadata_for_registry(&registry, request.staged);
    let PublishPlan {
        mut outcome,
        new_index,
    } = plan_publish(&registry, request, &metadata)?;

    let Some(new_index) = new_index else {
        // Byte-identical republication: the index already records
        // this revision.  The no-op is also the self-heal path:
        // re-place a missing artifact file, and rewrite one whose
        // bytes drifted from the staged archive (truncation or
        // corruption would fail checksum verification on every
        // fetch, and republishing is the natural repair).
        let stored = fs::read(&outcome.artifact_path).ok();
        if stored.as_deref() != Some(request.staged.archive_bytes.as_slice()) {
            ensure_parent_dir(&outcome.artifact_path)?;
            atomically_write(&outcome.artifact_path, &request.staged.archive_bytes)?;
            outcome.registry_modified = true;
        }
        return Ok(outcome);
    };

    ensure_parent_dir(&outcome.artifact_path)?;
    ensure_parent_dir(&outcome.package_index_path)?;

    // Phase 1: place the artifact via atomic rename.
    atomically_write(&outcome.artifact_path, &request.staged.archive_bytes)?;

    // Phase 2: update the index.  On failure, remove the phase-1
    // artifact: `plan_publish` found no file at that path and the
    // lock excludes other publishers, so the removal deletes only
    // this run's bytes.
    let write_index = || -> Result<(), RegistryError> {
        let body = render(&new_index)?;
        atomically_write(&outcome.package_index_path, body.as_bytes())
    };
    if let Err(err) = write_index() {
        // If the rollback itself fails the registry is left with an
        // orphaned artifact; surface that now (with the remedy)
        // instead of letting the *next* publish fail with a bare
        // `OrphanedArtifact` whose cause is long gone.
        if let Err(cleanup) = fs::remove_file(&outcome.artifact_path) {
            return Err(RegistryError::PublishRollback {
                index_error: Box::new(err),
                artifact_path: outcome.artifact_path.clone(),
                cleanup,
            });
        }
        return Err(err);
    }

    Ok(RegistryPublishOutcome {
        registry_modified: true,
        ..outcome
    })
}

/// Both registry paths nest at least one directory below the registry
/// root, so `parent()` is always `Some`.
fn ensure_parent_dir(path: &Path) -> Result<(), RegistryError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| RegistryError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// Everything [`publish_locked`] needs decided before it writes:
/// the reported outcome, and the fully-spliced index document, or
/// `None` when the index already records the revision.
struct PublishPlan {
    outcome: RegistryPublishOutcome,
    new_index: Option<PackageIndex>,
}

/// Build a [`PublishPlan`] without writing anything.  Validates
/// every pre-write rule: the revision semantics of
/// [`insert_version`] (no-op / opt-in / collision), and the
/// per-revision orphaned-artifact
/// check (an artifact file present on disk for a revision the index
/// does not record is refused rather than silently overwritten).
fn plan_publish(
    registry: &FileRegistry,
    request: &RegistryPublishRequest<'_>,
    metadata: &PackageMetadata,
) -> Result<PublishPlan, RegistryError> {
    let staged = request.staged;
    // Paths derive from the *typed* staged identity; staging derives
    // the metadata from the same package, so the two agree.
    let package_index_path = registry.package_index_path(&staged.name);
    // Index readers refuse a version entry without a license, so the
    // writer never emits one.
    if metadata.license.is_none() {
        return Err(RegistryError::PackageIndexInvalid {
            path: package_index_path,
            message: "metadata declares no `license`".to_owned(),
        });
    }
    let revision = crate::index::revision_of(metadata).to_owned();
    let artifact_path = registry.artifact_path(&staged.name, &staged.version, &revision);

    registry.refuse_symlinks_below(&package_index_path)?;
    registry.refuse_symlinks_below(&artifact_path)?;

    let existing = read_optional(&package_index_path)?;
    let new_index = insert_version(
        existing,
        &package_index_path,
        &staged.version,
        metadata,
        &publish_stamp(),
        request.new_revision,
    )?;

    if new_index.is_some() && artifact_path.exists() {
        return Err(RegistryError::OrphanedArtifact {
            name: metadata.name.clone(),
            version: metadata.version.clone(),
            revision,
        });
    }

    Ok(PublishPlan {
        outcome: RegistryPublishOutcome {
            registry_dir: registry.root().to_path_buf(),
            package_index_path,
            artifact_path,
            registry_modified: false,
            registry_initialized: registry.was_initialized_now(),
            source_path: registry.relative_source_path(&staged.name, &staged.version, &revision),
            checksum: metadata.checksum.clone(),
            no_op: new_index.is_none(),
            revision,
        },
        new_index,
    })
}

/// Re-render the staged package's metadata against the actual
/// registry on disk so the `source.path` field always points at
/// where the artifact will land.
fn staged_metadata_for_registry(
    registry: &FileRegistry,
    staged: &StagedPackage,
) -> PackageMetadata {
    let mut metadata = staged.metadata.clone();
    let revision = crate::index::revision_of(&metadata).to_owned();
    metadata.source.path = registry.relative_source_path(&staged.name, &staged.version, &revision);
    metadata
}

/// UTC `YYYY-MM-DDTHH:MM:SSZ` stamp for a freshly published
/// revision.  Publish time is genuinely new information, so this is
/// the one wall-clock read in the crate; everything else in the
/// written registry stays a pure function of its inputs.
fn publish_stamp() -> String {
    let now = std::time::SystemTime::now().max(std::time::UNIX_EPOCH);
    humantime::format_rfc3339_seconds(now).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_core::PackageName;
    use cabin_package::{PackageMetadata, SourceMetadata};
    use predicates::prelude::*;
    use std::assert_matches;
    use std::collections::BTreeMap;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// The packaging-revision id a staged package will publish under.
    fn rev_of(staged: &StagedPackage) -> &str {
        staged.checksum.revision_id()
    }

    fn staged(name: &str, version: &str, body: &[u8]) -> StagedPackage {
        let checksum = cabin_core::Checksum::of_bytes(body);
        StagedPackage {
            name: pkg(name),
            version: ver(version),
            archive_bytes: body.to_vec(),
            checksum: checksum.clone(),
            package: cabin_core::Package::new(pkg(name), ver(version), Vec::new(), Vec::new())
                .unwrap(),
            metadata: PackageMetadata {
                schema: 1,
                name: name.to_owned(),
                version: version.to_owned(),
                dependencies: BTreeMap::new(),
                dev_dependencies: BTreeMap::new(),
                build_dependencies: BTreeMap::new(),
                features: Default::default(),
                profiles: Default::default(),
                toolchain: Default::default(),
                build: Default::default(),
                compiler_wrapper: Default::default(),
                language: Default::default(),
                standards: Default::default(),
                links: Default::default(),
                upstream: None,
                license: Some(cabin_core::LicenseExpression::new("MIT").unwrap()),
                display: Default::default(),
                build_script: None,
                yanked: false,
                checksum,
                // `staged_metadata_for_registry` overrides this.
                source: SourceMetadata {
                    kind: "archive".to_owned(),
                    path: {
                        let n = pkg(name);
                        let climb = if n.is_scoped() { "../../" } else { "../" };
                        let dirs = n.path_components().collect::<Vec<_>>().join("/");
                        format!("{climb}archives/{dirs}/{}-{version}.zip", n.artifact_stem())
                    },
                    format: "zip".to_owned(),
                },
            },
        }
    }

    #[test]
    fn publish_writes_layout_and_artifact() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let staged = staged("fmtlib/fmt", "10.2.1", b"hello world");
        let outcome = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &staged,
            new_revision: false,
        })
        .unwrap();
        assert!(outcome.registry_modified);
        assert!(outcome.registry_initialized);
        assert!(outcome.artifact_path.is_file());
        assert!(outcome.package_index_path.is_file());
        // Lock released on success: a fresh acquire succeeds.
        RegistryLock::acquire(registry_dir.path()).unwrap();
        // Source path is registry-relative and revision-qualified.
        assert_eq!(
            outcome.source_path,
            format!(
                "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(&staged)
            )
        );
        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(&outcome.package_index_path).unwrap()).unwrap();
        let revision = &index["versions"]["10.2.1"]["revisions"][&outcome.revision];
        let stamp = revision["published-at"].as_str().unwrap();
        assert_eq!(
            stamp.replace(|c: char| c.is_ascii_digit(), "0"),
            "0000-00-00T00:00:00Z",
            "{stamp}"
        );
    }

    /// A link anywhere below the root is refused before anything is
    /// read or written through it; the root itself may be one.
    #[cfg(unix)]
    #[test]
    fn publish_writes_through_no_link_below_the_root() {
        let staged = staged("fmtlib/fmt", "10.2.1", b"bytes");
        for link in [
            "packages",
            "archives",
            "packages/fmtlib",
            "packages/fmtlib/fmt.json",
            "archives/fmtlib/fmt",
        ] {
            let dir = TempDir::new().unwrap();
            let outside = dir.child("outside");
            outside.create_dir_all().unwrap();
            let registry = dir.path().join("registry");
            let link = registry.join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(outside.path(), &link).unwrap();
            let request = RegistryPublishRequest {
                registry_dir: &registry,
                staged: &staged,
                new_revision: false,
            };

            for result in [validate_publish(&request), publish_to_registry(&request)] {
                assert_matches!(
                    result.unwrap_err(),
                    RegistryError::SymlinkInRegistry { path } if path == link
                );
            }
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0, "{link:?}");
        }

        let dir = TempDir::new().unwrap();
        let real = dir.child("real");
        real.create_dir_all().unwrap();
        let root = dir.path().join("registry");
        std::os::unix::fs::symlink(real.path(), &root).unwrap();
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: &root,
            staged: &staged,
            new_revision: false,
        })
        .unwrap();
    }

    #[test]
    fn publish_without_a_license_fails_and_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let mut s = staged("fmtlib/fmt", "10.2.1", b"body");
        s.metadata.license = None;
        let request = RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &s,
            new_revision: false,
        };
        for err in [
            validate_publish(&request).unwrap_err(),
            publish_to_registry(&request).unwrap_err(),
        ] {
            assert_matches!(
                err,
                RegistryError::PackageIndexInvalid { ref message, .. } if message.contains("license")
            );
        }
        assert!(
            !registry_dir
                .path()
                .join("packages/fmtlib/fmt.json")
                .exists()
        );
        assert!(!registry_dir.path().join("archives/fmtlib").exists());
    }

    #[test]
    fn duplicate_publish_fails_and_does_not_mutate() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let s = staged("fmtlib/fmt", "10.2.1", b"first");
        let first = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &s,
            new_revision: false,
        })
        .unwrap();
        let index = fs::read(&first.package_index_path).unwrap();

        let again = staged("fmtlib/fmt", "10.2.1", b"second");
        let err = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &again,
            new_revision: false,
        })
        .unwrap_err();
        match err {
            RegistryError::NewRevisionRequiresOptIn { name, version } => {
                assert_eq!(name, "fmtlib/fmt");
                assert_eq!(version, "10.2.1");
            }
            other => panic!("expected NewRevisionRequiresOptIn, got {other:?}"),
        }
        assert_eq!(fs::read(first.package_index_path).unwrap(), index);
        let archive = |staged: &StagedPackage| {
            registry_dir.path().join(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(staged)
            ))
        };
        assert_eq!(fs::read(archive(&s)).unwrap(), b"first");
        assert!(!archive(&again).try_exists().unwrap());
        RegistryLock::acquire(registry_dir.path()).unwrap();
    }

    /// Republishing byte-identical content maps onto the recorded
    /// revision: success, `no_op`, and no bytes rewritten.
    #[test]
    fn identical_republication_no_ops() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let s = staged("fmtlib/fmt", "10.2.1", b"same bytes");
        let request = RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &s,
            new_revision: false,
        };
        let first = publish_to_registry(&request).unwrap();
        assert!(!first.no_op);
        let index_before = fs::read_to_string(&first.package_index_path).unwrap();

        let second = publish_to_registry(&request).unwrap();
        assert!(second.no_op);
        assert!(!second.registry_modified);
        assert_eq!(second.revision, rev_of(&s));
        assert_eq!(
            fs::read_to_string(&second.package_index_path).unwrap(),
            index_before
        );

        // A missing artifact file is re-placed by the no-op path.
        fs::remove_file(&first.artifact_path).unwrap();
        let healed = publish_to_registry(&request).unwrap();
        assert!(healed.no_op);
        assert!(healed.registry_modified);
        assert_eq!(fs::read(&healed.artifact_path).unwrap(), b"same bytes");

        // So is one whose bytes drifted from the recorded revision:
        // every fetch would fail checksum verification, and the
        // byte-identical republish is the natural repair.
        fs::write(&first.artifact_path, b"corrupted").unwrap();
        let healed = publish_to_registry(&request).unwrap();
        assert!(healed.no_op);
        assert!(healed.registry_modified);
        assert_eq!(fs::read(&healed.artifact_path).unwrap(), b"same bytes");
    }

    /// The `--new-revision` opt-in publishes changed bytes as a new
    /// current revision; the superseded revision's artifact and index
    /// entry stay in place.
    #[test]
    fn opt_in_publishes_a_new_revision_beside_the_old_one() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let first = staged("fmtlib/fmt", "10.2.1", b"first");
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &first,
            new_revision: false,
        })
        .unwrap();

        let second = staged("fmtlib/fmt", "10.2.1", b"second");
        let outcome = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &second,
            new_revision: true,
        })
        .unwrap();
        assert!(!outcome.no_op);
        assert_eq!(outcome.revision, rev_of(&second));

        let body =
            fs::read_to_string(registry_dir.path().join("packages/fmtlib/fmt.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let entry = &value["versions"]["10.2.1"];
        assert_eq!(entry["revision"], rev_of(&second));
        let revisions = entry["revisions"].as_object().unwrap();
        assert_eq!(revisions.len(), 2);
        assert_eq!(
            revisions[rev_of(&first)]["checksum"],
            first.checksum.as_str()
        );
        assert_eq!(
            revisions[rev_of(&second)]["checksum"],
            second.checksum.as_str()
        );
        // Both revisions' bytes remain fetchable.
        for (staged, bytes) in [(&first, b"first".as_slice()), (&second, b"second")] {
            let path = registry_dir.path().join(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(staged)
            ));
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn second_version_is_appended_not_replaced() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let v1 = staged("fmtlib/fmt", "10.1.0", b"v1");
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &v1,
            new_revision: false,
        })
        .unwrap();
        let v2 = staged("fmtlib/fmt", "10.2.1", b"v2");
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &v2,
            new_revision: false,
        })
        .unwrap();
        let body =
            fs::read_to_string(registry_dir.path().join("packages/fmtlib/fmt.json")).unwrap();
        assert!(body.contains("10.1.0"));
        assert!(body.contains("10.2.1"));
        registry_dir
            .child(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.1.0-{}.zip",
                rev_of(&v1)
            ))
            .assert(predicate::path::is_file());
        registry_dir
            .child(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(&v2)
            ))
            .assert(predicate::path::is_file());
    }

    #[test]
    fn validate_publish_does_not_mutate_registry() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let s = staged("fmtlib/fmt", "10.2.1", b"hi");
        let outcome = validate_publish(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &s,
            new_revision: false,
        })
        .unwrap();
        assert!(!outcome.registry_modified);
        assert!(outcome.registry_initialized);
        // Nothing should have been created.
        registry_dir
            .child("config.json")
            .assert(predicate::path::missing());
        registry_dir
            .child(".cabin-registry.lock")
            .assert(predicate::path::missing());
    }

    #[test]
    fn validate_publish_detects_missing_opt_in_against_existing_registry() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &staged("fmtlib/fmt", "10.2.1", b"v1"),
            new_revision: false,
        })
        .unwrap();
        let err = validate_publish(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &staged("fmtlib/fmt", "10.2.1", b"v2"),
            new_revision: false,
        })
        .unwrap_err();
        assert_matches!(err, RegistryError::NewRevisionRequiresOptIn { .. });
        // The dry run reports the respin outcome without writing when
        // the opt-in is given.
        let outcome = validate_publish(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &staged("fmtlib/fmt", "10.2.1", b"v2"),
            new_revision: true,
        })
        .unwrap();
        assert!(!outcome.registry_modified);
        assert!(!outcome.no_op);
    }

    /// An index whose version key is not `SemVer`, or that lists the
    /// version to publish without `revisions`, is refused by its path and
    /// stays as it is.
    #[test]
    fn invalid_existing_version_leaves_index_intact_and_no_new_artifact() {
        for (versions, not_json) in [(r#"{"invalid":{}}"#, true), (r#"{"10.2.1":{}}"#, false)] {
            let dir = TempDir::new().unwrap();
            let registry = FileRegistry::inspect(dir.path()).unwrap();
            let incoming = staged("fmtlib/fmt", "10.2.1", b"new bytes");
            let index = registry.package_index_path(&incoming.name);
            let artifact =
                registry.artifact_path(&incoming.name, &ver("10.2.1"), rev_of(&incoming));
            let original = format!(r#"{{"schema":1,"name":"fmtlib/fmt","versions":{versions}}}"#);
            dir.child("packages/fmtlib/fmt.json")
                .write_str(&original)
                .unwrap();

            let err = publish_to_registry(&RegistryPublishRequest {
                registry_dir: dir.path(),
                staged: &incoming,
                new_revision: false,
            })
            .unwrap_err();

            if not_json {
                assert_matches!(err, RegistryError::PackageIndexJson { path, .. } if path == index);
            } else {
                assert_matches!(err, RegistryError::PackageIndexInvalid { path, message }
                    if path == index && message.contains("no `revisions` map"));
            }
            assert_eq!(fs::read_to_string(&index).unwrap(), original);
            assert!(!artifact.try_exists().unwrap());
            RegistryLock::acquire(dir.path()).unwrap();
        }
    }

    #[test]
    fn orphaned_artifact_is_reported() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        // Initialize registry, then drop an artifact directly (at the
        // revision-qualified path the incoming publish will target)
        // without updating the index - that's the "orphan" state.
        FileRegistry::inspect(registry_dir.path())
            .unwrap()
            .initialize()
            .unwrap();
        let incoming = staged("fmtlib/fmt", "10.2.1", b"new bytes");
        registry_dir
            .child(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(&incoming)
            ))
            .write_binary(b"orphan")
            .unwrap();

        let err = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &incoming,
            new_revision: false,
        })
        .unwrap_err();
        assert_matches!(err, RegistryError::OrphanedArtifact { .. });
    }

    #[test]
    fn lock_collision_fails_clearly() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        // Hold the lock the way a concurrent publish would.
        let _held = RegistryLock::acquire(registry_dir.path()).unwrap();

        let err = publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &staged("fmtlib/fmt", "10.2.1", b"x"),
            new_revision: false,
        })
        .unwrap_err();
        assert_matches!(err, RegistryError::Locked);
    }

    #[test]
    fn published_metadata_uses_registry_relative_source_path() {
        let dir = TempDir::new().unwrap();
        let registry_dir = dir.child("registry");
        let s = staged("fmtlib/fmt", "10.2.1", b"x");
        publish_to_registry(&RegistryPublishRequest {
            registry_dir: registry_dir.path(),
            staged: &s,
            new_revision: false,
        })
        .unwrap();
        let body =
            fs::read_to_string(registry_dir.path().join("packages/fmtlib/fmt.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let source = &value["versions"]["10.2.1"]["revisions"][rev_of(&s)]["source"];
        assert_eq!(source["type"], "archive");
        assert_eq!(source["format"], "zip");
        assert_eq!(
            source["path"],
            format!(
                "../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
                rev_of(&s)
            )
        );
    }

    /// The index write fails after the archive is in place: the
    /// registry's `archives` directory is where the index file must go.
    #[test]
    fn a_failed_index_write_removes_the_new_artifact() {
        let dir = TempDir::new().unwrap();
        dir.child("config.json")
            .write_str(
                r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"packages/fmtlib/fmt.json"}"#,
            )
            .unwrap();
        let incoming = staged("fmtlib/fmt", "10.2.1", b"new bytes");
        let registry = FileRegistry::inspect(dir.path()).unwrap();
        let index = registry.package_index_path(&incoming.name);
        let artifact = registry.artifact_path(&incoming.name, &ver("10.2.1"), rev_of(&incoming));
        assert!(artifact.starts_with(&index));

        let err = publish_to_registry(&RegistryPublishRequest {
            registry_dir: dir.path(),
            staged: &incoming,
            new_revision: false,
        })
        .unwrap_err();

        assert_matches!(err, RegistryError::Io { path, .. } if path == index);
        assert!(artifact.parent().unwrap().is_dir());
        assert!(!artifact.try_exists().unwrap());
        RegistryLock::acquire(dir.path()).unwrap();
    }

    #[test]
    fn a_failed_rollback_shows_both_causes_once() {
        let err = RegistryError::PublishRollback {
            index_error: Box::new(RegistryError::Io {
                path: "fmt.json".into(),
                source: std::io::Error::other("index cause"),
            }),
            artifact_path: "fmt.zip".into(),
            cleanup: std::io::Error::other("cleanup cause"),
        };
        let chain = std::iter::successors(Some(&err as &dyn std::error::Error), |err| err.source());
        let rendered = chain
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ");
        assert_eq!(rendered.matches("index cause").count(), 1, "{rendered}");
        assert_eq!(rendered.matches("cleanup cause").count(), 1, "{rendered}");
    }
}
