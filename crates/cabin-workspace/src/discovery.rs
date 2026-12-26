//! Workspace root discovery.
//!
//! `cabin` commands are usually run from inside a workspace.  The CLI
//! walks upward from the current directory, or from the directory of
//! the manifest `--manifest-path` names, looking for a `cabin.toml`
//! that contains a `[workspace]` table.  When one is found, commands
//! load that root manifest; otherwise they load the nearest package's.
//!
//! This module is filesystem-only - it never touches the network.  The
//! caller decides whether to honor the discovered workspace or fall
//! back to a directly-supplied manifest.

use std::path::{Path, PathBuf};

use cabin_manifest::{ParsedManifest, WorkspaceTable};

use crate::error::WorkspaceError;
use crate::loader::{canonicalize, expand_workspace_members};

/// Result of [`discover_manifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredManifest {
    /// Absolute path to the `cabin.toml` to load: the workspace root's,
    /// or that of a package outside any workspace.
    pub manifest_path: PathBuf,
    /// Directory containing `manifest_path`.
    pub root_dir: PathBuf,
    /// The manifest of the package `start` belongs to, when that is a
    /// workspace member.  For the root's own package it is unset if the
    /// workspace declares `default-members`, which then say what a
    /// command at the root acts on.
    pub member: Option<PathBuf>,
}

/// Walk upward from `start` looking for the `cabin.toml` to load.
/// That is the workspace root's when a single root is found and
/// honored, and otherwise (no root, or the only one `exclude`s the
/// package) the manifest nearest to `start`.  Returns `Ok(None)` when
/// the walk finds no manifest at all, and a
/// [`WorkspaceError::NestedWorkspaceDiscovery`] error when the
/// walk finds two or more `[workspace]`-bearing manifests
/// stacked above `start`.  Manifest parse errors are surfaced as
/// [`WorkspaceError::Manifest`] so the user sees the bad file.
///
/// Stacked roots force the user to disambiguate (typically with
/// `--manifest-path`) so a command run inside a nested workspace never
/// silently operates on the outer one, or vice versa.
///
/// A manifest found above `start` is the trust boundary for every
/// setting discovery applies on the user's behalf (`[toolchain]`,
/// `[patch]`, the `.cabin/config.toml` beside it).  Unless `start` is
/// its own directory, the nearest manifest is honored only when it
/// passes `root_trusted` against `start`, and a root above it only when
/// it passes against that manifest and lists it as a member
/// (`root_claims_package`).  Otherwise an ancestor another user can
/// write to - `/tmp`, a shared mount - could plant a manifest whose
/// toolchain runs for everything below it.  A root above the nearest
/// manifest that fails the check does not count as one, so it cannot
/// hide or nest a root that passes.
///
/// Discovery stays a pure filesystem walk: no network, no
/// symlink follow beyond what the OS already does for
/// `Path::is_file`, and a stop at the filesystem root.
///
/// The outcome rests on which files exist, who owns them and what the
/// TOML parser reads, none of which Verus has a model of.  It assumes
/// that no trusted file changes during the walk; the tests below cover
/// each outcome.
///
/// # Errors
/// Returns [`WorkspaceError::NestedWorkspaceDiscovery`] when two or
/// more `[workspace]`-bearing manifests are stacked above `start`,
/// [`WorkspaceError::UntrustedWorkspaceRoot`] when the first manifest
/// above a `start` without one fails the owner, mode, link-count, or
/// symlink check, or every root above the nearest manifest does
/// (counting files that do not parse),
/// [`WorkspaceError::UnclaimedPackage`] when it does not list the
/// nearest package as a member, and propagates [`WorkspaceError::Manifest`] from
/// `parse_manifest` when an encountered `cabin.toml` fails to parse.
///
/// # Panics
/// Panics only if the slice-pattern invariant were violated: the
/// `.unwrap()`/`.first()`/`.last()` calls run inside match arms that
/// have already proved `found` holds exactly one element (the
/// `[_only]` arm) or two-or-more elements (the `_` arm), so the
/// `Option`s are always `Some`, and `nearest` is set whenever `found`
/// is non-empty.
#[tracing::instrument(level = "debug", skip_all)]
pub fn discover_manifest(start: &Path) -> Result<Option<DiscoveredManifest>, WorkspaceError> {
    let mut current = start.to_path_buf();
    if current.is_relative()
        && let Ok(abs) = std::env::current_dir().map(|cwd| cwd.join(&current))
    {
        current = abs;
    }
    let start = current.clone();
    let mut found: Vec<(DiscoveredManifest, WorkspaceTable)> = Vec::new();
    // The manifest nearest to `start`, root or not: the package the
    // invocation belongs to when it is not a root itself.
    let mut nearest: Option<PathBuf> = None;
    // The first root (or manifest that does not parse) above `nearest`
    // that another user could have put there.  It is an error only when
    // the walk finds no other root: it must not hide one.
    let mut refused: Option<WorkspaceError> = None;
    loop {
        let candidate = current.join("cabin.toml");
        if candidate.is_file() {
            let parsed = parse_manifest(&candidate);
            let anchor = nearest.as_ref().unwrap_or(&start);
            if current == start || root_trusted(&candidate, anchor) {
                let parsed = parsed?;
                nearest.get_or_insert_with(|| candidate.clone());
                if let Some(workspace) = parsed.workspace {
                    let root_is_member =
                        parsed.package.is_some() && workspace.default_members.is_empty();
                    found.push((
                        DiscoveredManifest {
                            member: root_is_member.then(|| candidate.clone()),
                            manifest_path: candidate,
                            root_dir: current.clone(),
                        },
                        workspace,
                    ));
                }
            } else {
                let untrusted = WorkspaceError::UntrustedWorkspaceRoot {
                    path: anchor.clone(),
                    root: candidate,
                };
                // Nothing says yet which package this is about, and what
                // is trusted next would be trusted on this one's behalf.
                if nearest.is_none() {
                    return Err(untrusted);
                }
                if !matches!(&parsed, Ok(package) if package.workspace.is_none()) {
                    refused.get_or_insert(untrusted);
                }
            }
        }
        match current.parent() {
            Some(parent) if parent != current => {
                current = parent.to_path_buf();
            }
            _ => break,
        }
    }
    match found.as_slice() {
        [] => match refused {
            Some(refused) => Err(refused),
            None => Ok(nearest.map(lone_package)),
        },
        [_only] => {
            let (root, workspace) = found.into_iter().next().unwrap();
            let nearest = nearest.unwrap();
            if nearest == root.manifest_path {
                Ok(Some(root))
            } else if root_claims_package(&root, &workspace, &nearest)? {
                Ok(Some(DiscoveredManifest {
                    member: Some(nearest),
                    ..root
                }))
            } else {
                Ok(Some(lone_package(nearest)))
            }
        }
        _ => {
            // Refuse to pick among stacked roots.  `found` is
            // ordered nearest-first because the walk goes upward from
            // `start`.
            let nearest = &found.first().unwrap().0;
            let outer = &found.last().unwrap().0;
            Err(WorkspaceError::NestedWorkspaceDiscovery {
                nearest: nearest.manifest_path.clone(),
                outer: outer.manifest_path.clone(),
            })
        }
    }
}

/// The package manifest `package`, to be loaded without a workspace.
fn lone_package(package: PathBuf) -> DiscoveredManifest {
    DiscoveredManifest {
        root_dir: package.parent().unwrap_or(&package).to_path_buf(),
        manifest_path: package,
        member: None,
    }
}

/// Whether `root`, found above the package manifest `package`, claims
/// it: `Ok(true)` when the root lists the package as a member,
/// `Ok(false)` when the root `exclude`s it (the package builds
/// standalone, as if no root were above it).  A package the root
/// neither lists nor excludes is an error - the user adds it,
/// excludes it, or picks a manifest explicitly.
fn root_claims_package(
    root: &DiscoveredManifest,
    workspace: &WorkspaceTable,
    package: &Path,
) -> Result<bool, WorkspaceError> {
    let members = expand_workspace_members(&root.root_dir, &workspace.members, &workspace.exclude)?;
    let canonical_package = canonicalize(package)?;
    if members.included.contains(&canonical_package) {
        return Ok(true);
    }
    let root_dir = canonicalize(&root.root_dir)?;
    let excluded = members
        .excluded
        .iter()
        .filter_map(|rel| canonicalize(&root_dir.join(rel).join("cabin.toml")).ok())
        .any(|manifest| manifest == canonical_package);
    if excluded {
        return Ok(false);
    }
    Err(WorkspaceError::UnclaimedPackage {
        package: package.to_path_buf(),
        root: root.manifest_path.clone(),
    })
}

/// Whether the root manifest `root_manifest` may be trusted on behalf
/// of `anchor` (the nearest package manifest, or the start directory).
/// Something that cannot be inspected may not: an error here would let
/// whoever planted it stop every command below it.
pub(crate) fn root_trusted(root_manifest: &Path, anchor: &Path) -> bool {
    private_to_owner(root_manifest, anchor).unwrap_or(false)
}

/// The checks behind [`root_trusted`]: the manifest itself - not a
/// symlink target, which another user could point at a file the
/// anchor's owner does own - and its directory have the anchor's owner, the manifest has a single link (a hard link is
/// the same borrowing trick on hosts that allow linking to another
/// user's file), and neither is world-writable, so no other user could
/// have planted, edited or swapped the entry (`/tmp` and shared drop
/// directories fail this; group-writable team checkouts pass).  The root's `.cabin/config.toml`
/// is read for every package below the root too, so it and its directory
/// pass the same checks when present.  None of the four may be a symlink:
/// the link's own metadata says nothing about who controls the target
/// (a link into a shared directory would pass every check above while
/// another user swaps the file it resolves to).
#[cfg(unix)]
fn private_to_owner(root_manifest: &Path, anchor: &Path) -> std::io::Result<bool> {
    use std::fs::Metadata;
    use std::os::unix::fs::MetadataExt;
    let lstat = |path: &Path| match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let Some(anchor) = lstat(anchor)? else {
        return Ok(false);
    };
    let private = |meta: &Metadata, file: bool| {
        !meta.file_type().is_symlink()
            && meta.uid() == anchor.uid()
            && meta.mode() & 0o002 == 0
            && (!file || meta.nlink() == 1)
    };
    let root_dir = root_manifest.parent().unwrap_or(root_manifest);
    let config_dir = root_dir.join(".cabin");
    let config = config_dir.join("config.toml");
    // The manifest and its directory were just read, so their absence
    // now means the entry changed underneath us: refuse rather than
    // skip.  The config file and its directory are optional.
    let mut trusted = true;
    for (path, file, required) in [
        (root_manifest, true, true),
        (root_dir, false, true),
        (config_dir.as_path(), false, false),
        (config.as_path(), true, false),
    ] {
        trusted &= match lstat(path)? {
            Some(meta) => private(&meta, file),
            None => !required,
        };
    }
    Ok(trusted)
}

/// The Windows form of the Unix check, the comparison Git's
/// `safe.directory` makes: the root manifest, its directory, and the
/// root's `.cabin/` and `.cabin/config.toml` when present must have the
/// anchor's owner SID and must not be symlinks or junctions.  A non-admin
/// can only make itself the owner of what it creates, so this refuses a
/// root another user planted in a directory everyone can create files in.
/// There is no mode-bit or link-count analogue: a file the anchor's owner
/// owns but whose DACL lets other users write it is still trusted.
#[cfg(windows)]
fn private_to_owner(root_manifest: &Path, anchor: &Path) -> std::io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{GetLengthSid, OWNER_SECURITY_INFORMATION};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
    };
    // Whether `path` itself (never a reparse target) is a symlink or
    // junction, and its owner SID's bytes, empty when it has none.
    // One handle answers both, so the entry cannot be swapped in between.
    let lstat = |path: &Path| {
        let file = match std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let symlink = file.metadata()?.file_type().is_symlink();
        let mut owner = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: the handle is open with READ_CONTROL, which reading the
        // owner needs.  On success `owner` (when non-null) points into
        // `descriptor`, which the call allocated; the SID is copied out
        // before `LocalFree` releases it.
        let sid = unsafe {
            let status = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &raw mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &raw mut descriptor,
            );
            if status != ERROR_SUCCESS {
                return Err(std::io::Error::from_raw_os_error(status.cast_signed()));
            }
            let sid = if owner.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize)
                    .to_vec()
            };
            LocalFree(descriptor);
            sid
        };
        Ok(Some((symlink, sid)))
    };
    let Some((_, anchor_owner)) = lstat(anchor)? else {
        return Ok(false);
    };
    let root_dir = root_manifest.parent().unwrap_or(root_manifest);
    let config_dir = root_dir.join(".cabin");
    let config = config_dir.join("config.toml");
    // As on Unix, the manifest and its directory are required; the
    // config file and its directory are optional.
    let mut entries = Vec::new();
    for (path, required) in [
        (root_manifest, true),
        (root_dir, true),
        (config_dir.as_path(), false),
        (config.as_path(), false),
    ] {
        entries.push((lstat(path)?, required));
    }
    Ok(owners_trusted(&anchor_owner, &entries))
}

/// The Everyone SID, S-1-1-0: revision 1, one subauthority, the world
/// authority (big-endian 1), subauthority 0.
#[cfg(any(windows, test))]
const EVERYONE_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];

/// `(is_symlink, owner SID bytes)` of an entry, `None` when it is missing.
#[cfg(any(windows, test))]
type OwnerEntry = Option<(bool, Vec<u8>)>;

/// The decision behind the Windows `private_to_owner`: every present entry
/// is no symlink and has the anchor's owner, and every missing entry is
/// optional.  An empty or Everyone anchor owner never matches: FAT and
/// exFAT volumes report every file as owned by Everyone, so equal owners
/// there say nothing about who created the file.
#[cfg(any(windows, test))]
fn owners_trusted(anchor_owner: &[u8], entries: &[(OwnerEntry, bool)]) -> bool {
    !anchor_owner.is_empty()
        && anchor_owner != EVERYONE_SID
        && entries.iter().all(|(entry, required)| match entry {
            Some((symlink, owner)) => !symlink && owner == anchor_owner,
            None => !required,
        })
}

fn parse_manifest(path: &Path) -> Result<ParsedManifest, WorkspaceError> {
    cabin_manifest::load_manifest(path).map_err(|source| WorkspaceError::Manifest {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    #[test]
    fn finds_workspace_root_from_member_dir() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/app"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        let found = discover_manifest(&dir.path().join("packages/app"))
            .unwrap()
            .expect("workspace root should be discovered");
        assert_eq!(found.root_dir, dir.path());
        assert_eq!(found.manifest_path, dir.path().join("cabin.toml"));
    }

    #[test]
    fn finds_workspace_root_from_root_dir() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r"[workspace]
members = []
",
            )
            .unwrap();
        let found = discover_manifest(dir.path()).unwrap().unwrap();
        assert_eq!(found.root_dir, dir.path());
    }

    /// Assumes no ancestor of the temporary directory holds a manifest.
    #[test]
    fn a_package_outside_a_workspace_is_found_from_its_subdirectories() {
        let dir = TempDir::new().unwrap();
        assert_eq!(discover_manifest(dir.path()).unwrap(), None);
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "only"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir.child("src/detail").create_dir_all().unwrap();
        for start in ["", "src/detail"] {
            let found = discover_manifest(&dir.path().join(start)).unwrap().unwrap();
            assert_eq!(found.manifest_path, dir.path().join("cabin.toml"));
            assert_eq!(found.member, None);
        }
        // Its toolchain would run for whoever stands below it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |mode| std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(dir.path(), mode(0o1777)).unwrap();
            assert_matches!(
                discover_manifest(&dir.path().join("src")),
                Err(WorkspaceError::UntrustedWorkspaceRoot { .. })
            );
            assert!(discover_manifest(dir.path()).unwrap().is_some());
            std::fs::set_permissions(dir.path(), mode(0o775)).unwrap();
        }
    }

    #[test]
    fn skips_non_workspace_manifests_and_keeps_walking() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/app"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        let found = discover_manifest(&dir.path().join("packages/app"))
            .unwrap()
            .expect("workspace root should be discovered");
        assert_eq!(found.manifest_path, dir.path().join("cabin.toml"));
    }

    /// A root found above a package is honored only for the members
    /// it lists: a package it neither lists nor excludes errors
    /// instead of silently adopting the root's toolchain and patches,
    /// while a subdirectory of a listed member still finds the root.
    #[test]
    fn unlisted_package_under_a_workspace_root_is_refused() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/app"]
"#,
            )
            .unwrap();
        dir.child("packages/app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir.child("packages/app/src").create_dir_all().unwrap();
        dir.child("scratch/other/cabin.toml")
            .write_str(
                r#"[package]
name = "other"
version = "0.1.0"
"#,
            )
            .unwrap();
        let found = discover_manifest(&dir.path().join("packages/app/src"))
            .unwrap()
            .expect("a member's subdirectory finds the root");
        assert_eq!(found.manifest_path, dir.path().join("cabin.toml"));
        assert_eq!(
            found.member,
            Some(dir.path().join("packages/app/cabin.toml"))
        );
        let err = discover_manifest(&dir.path().join("scratch/other"))
            .expect_err("an unlisted package must not adopt the root");
        match err {
            WorkspaceError::UnclaimedPackage { package, root } => {
                assert_eq!(package, dir.path().join("scratch/other/cabin.toml"));
                assert_eq!(root, dir.path().join("cabin.toml"));
            }
            other => panic!("expected UnclaimedPackage, got {other:?}"),
        }
    }

    /// A package the root `exclude`s builds standalone: discovery
    /// reports the package itself rather than the root or an error.
    #[test]
    fn excluded_package_under_a_workspace_root_builds_standalone() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["packages/*"]
exclude = ["packages/vendored"]
"#,
            )
            .unwrap();
        for name in ["app", "vendored"] {
            dir.child(format!("packages/{name}/cabin.toml"))
                .write_str(&format!(
                    r#"[package]
name = "{name}"
version = "0.1.0"
"#
                ))
                .unwrap();
        }
        dir.child("packages/vendored/src").create_dir_all().unwrap();
        let vendored = dir.path().join("packages/vendored/cabin.toml");
        for (start, manifest) in [
            ("packages/vendored", &vendored),
            ("packages/vendored/src", &vendored),
            ("packages/app", &dir.path().join("cabin.toml")),
        ] {
            let found = discover_manifest(&dir.path().join(start)).unwrap().unwrap();
            assert_eq!(&found.manifest_path, manifest, "{start}");
        }
        // An excluded member that is a symlink to a directory outside
        // the workspace (so its canonical path shares no prefix with the
        // root) is still recognized as excluded.
        #[cfg(unix)]
        {
            let elsewhere = TempDir::new().unwrap();
            elsewhere
                .child("vendored/cabin.toml")
                .write_str(
                    r#"[package]
name = "vendored"
version = "0.1.0"
"#,
                )
                .unwrap();
            std::fs::remove_dir_all(dir.path().join("packages/vendored")).unwrap();
            std::os::unix::fs::symlink(
                elsewhere.path().join("vendored"),
                dir.path().join("packages/vendored"),
            )
            .unwrap();
            let found = discover_manifest(&dir.path().join("packages/vendored")).unwrap();
            assert_eq!(found.unwrap().manifest_path, vendored);
        }
    }

    /// A root in a world-writable directory could have been planted
    /// by anyone, a world-writable root manifest or `.cabin/config.toml`
    /// edited by anyone, and a symlinked one swapped underneath by whoever
    /// controls the target's directory, so all are refused - from a member
    /// package and from a directory without a package of its own alike -
    /// while the same layout with private modes is honored.
    #[cfg(unix)]
    #[test]
    fn root_in_a_world_writable_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["app"]
"#,
            )
            .unwrap();
        dir.child("app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir.child("docs").create_dir_all().unwrap();
        dir.child(".cabin/config.toml").write_str("").unwrap();
        assert!(
            discover_manifest(&dir.path().join("docs"))
                .unwrap()
                .is_some()
        );
        let manifest = dir.path().join("cabin.toml");
        let config = dir.path().join(".cabin/config.toml");
        // One that does not parse is refused for where it is, and
        // reported for what it says only where nobody else could put it.
        let valid = std::fs::read(&manifest).unwrap();
        std::fs::write(&manifest, "[workspace").unwrap();
        let broken = || discover_manifest(&dir.path().join("app"));
        assert_matches!(broken(), Err(WorkspaceError::Manifest { .. }));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_matches!(broken(), Err(WorkspaceError::UntrustedWorkspaceRoot { .. }));
        // So is one whose configuration cannot be looked at.
        std::fs::write(&manifest, &valid).unwrap();
        let config_dir = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(config.parent().unwrap(), config_dir).unwrap();
        assert_matches!(broken(), Err(WorkspaceError::UntrustedWorkspaceRoot { .. }));
        let config_dir = std::fs::Permissions::from_mode(0o775);
        std::fs::set_permissions(config.parent().unwrap(), config_dir).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        for (path, mode) in [
            (dir.path(), 0o1777),
            (manifest.as_path(), 0o666),
            (config.parent().unwrap(), 0o1777),
            (config.as_path(), 0o666),
        ] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            for below in ["app", "docs"] {
                let err = discover_manifest(&dir.path().join(below))
                    .expect_err("a world-writable root is untrusted");
                match err {
                    WorkspaceError::UntrustedWorkspaceRoot { path, root } => {
                        let anchor = if below == "app" {
                            "app/cabin.toml"
                        } else {
                            "docs"
                        };
                        assert_eq!(path, dir.path().join(anchor));
                        assert_eq!(root, manifest);
                    }
                    other => panic!("expected UntrustedWorkspaceRoot, got {other:?}"),
                }
            }
            assert!(discover_manifest(dir.path()).unwrap().is_some());
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o775)).unwrap();
        }
        // The same files reached through a symlink are refused even
        // when the link and its target are private.
        let elsewhere = TempDir::new().unwrap();
        elsewhere.child("config.toml").write_str("").unwrap();
        std::fs::remove_file(&config).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("config.toml"), &config).unwrap();
        assert_matches!(
            discover_manifest(&dir.path().join("app")),
            Err(WorkspaceError::UntrustedWorkspaceRoot { .. })
        );
    }

    /// What another user could have planted, above a workspace or between
    /// its root and a member, does not hide that workspace.
    #[cfg(unix)]
    #[test]
    fn a_planted_manifest_does_not_hide_a_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        dir.child("ws/cabin.toml")
            .write_str("[workspace]\nmembers = [\"shared/app\"]\n")
            .unwrap();
        dir.child("ws/shared/app/cabin.toml")
            .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
            .unwrap();
        for shared in ["", "ws/shared"] {
            let shared = dir.path().join(shared);
            let planted = shared.join("cabin.toml");
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
            for contents in ["[workspace]\nmembers = [\"app\"]\n", "[workspace"] {
                std::fs::write(&planted, contents).unwrap();
                let found = discover_manifest(&dir.path().join("ws/shared/app"))
                    .unwrap()
                    .unwrap();
                assert_eq!(found.manifest_path, dir.path().join("ws/cabin.toml"));
                assert_eq!(
                    found.member,
                    Some(dir.path().join("ws/shared/app/cabin.toml"))
                );
            }
            std::fs::remove_file(&planted).unwrap();
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o775)).unwrap();
        }

        // Nor is a package trusted for a directory below it, or anything
        // above on that package's behalf.
        let app = dir.path().join("ws/shared/app");
        dir.child("ws/shared/app/src").create_dir_all().unwrap();
        assert!(discover_manifest(&app.join("src")).unwrap().is_some());
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(discover_manifest(&app).unwrap().is_some());
        // The outer root does not stand in for one that is refused.
        for workspace in ["", "[workspace]\n"] {
            dir.child("ws/shared/app/cabin.toml")
                .write_str(&format!(
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n{workspace}"
                ))
                .unwrap();
            assert_matches!(
                discover_manifest(&app.join("src")),
                Err(WorkspaceError::UntrustedWorkspaceRoot { .. })
            );
        }
    }

    /// A root and `.cabin/config.toml` the current user created are
    /// honored from a member package and from a directory without a
    /// package, so the owner-SID check does not refuse every workspace;
    /// a symlinked config is refused where the host lets us create one.
    /// Refusing another user's root needs a second account.
    #[cfg(windows)]
    #[test]
    fn root_owned_by_the_current_user_is_trusted() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["app"]
"#,
            )
            .unwrap();
        dir.child("app/cabin.toml")
            .write_str(
                r#"[package]
name = "app"
version = "0.1.0"
"#,
            )
            .unwrap();
        dir.child("docs").create_dir_all().unwrap();
        dir.child(".cabin/config.toml").write_str("").unwrap();
        for below in ["app", "docs"] {
            assert!(
                discover_manifest(&dir.path().join(below))
                    .unwrap()
                    .is_some()
            );
        }
        let elsewhere = TempDir::new().unwrap();
        elsewhere.child("config.toml").write_str("").unwrap();
        let config = dir.path().join(".cabin/config.toml");
        std::fs::remove_file(&config).unwrap();
        // Creating a symlink needs Developer Mode or elevation.
        if std::os::windows::fs::symlink_file(elsewhere.path().join("config.toml"), &config).is_ok()
        {
            assert_matches!(
                discover_manifest(&dir.path().join("app")),
                Err(WorkspaceError::UntrustedWorkspaceRoot { .. })
            );
        }
    }

    /// The Windows owner decision: equal owners pass; another owner on
    /// any present entry, a symlink, a missing required entry, or an
    /// Everyone (FAT/exFAT) owner refuses; a missing optional entry is
    /// skipped.
    #[test]
    fn owners_trusted_requires_the_anchor_owner() {
        let user = vec![1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 7, 0, 0, 0];
        let other = vec![1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 8, 0, 0, 0];
        let owned = |owner: &Vec<u8>| Some((false, owner.clone()));
        let entries = |manifest, dir, config_dir, config| {
            vec![
                (manifest, true),
                (dir, true),
                (config_dir, false),
                (config, false),
            ]
        };
        let all_user = entries(owned(&user), owned(&user), owned(&user), owned(&user));
        assert!(owners_trusted(&user, &all_user));
        for i in 0..4 {
            let mut mismatched = all_user.clone();
            mismatched[i].0 = owned(&other);
            assert!(
                !owners_trusted(&user, &mismatched),
                "entry {i} owned by another user"
            );
            let mut linked = all_user.clone();
            linked[i].0 = Some((true, user.clone()));
            assert!(!owners_trusted(&user, &linked), "entry {i} a symlink");
        }
        assert!(owners_trusted(
            &user,
            &entries(owned(&user), owned(&user), None, None)
        ));
        assert!(!owners_trusted(
            &user,
            &entries(None, owned(&user), None, None)
        ));
        assert!(!owners_trusted(
            &user,
            &entries(owned(&user), None, None, None)
        ));
        let everyone = EVERYONE_SID.to_vec();
        let fat = entries(owned(&everyone), owned(&everyone), None, None);
        assert!(!owners_trusted(&everyone, &fat));
        let ownerless = entries(
            Some((false, Vec::new())),
            Some((false, Vec::new())),
            None,
            None,
        );
        assert!(!owners_trusted(&[], &ownerless));
    }

    /// A root manifest that vanished between parsing and the trust
    /// check is refused instead of being treated like an absent
    /// optional file.
    #[test]
    fn root_trusted_refuses_a_missing_manifest() {
        let dir = TempDir::new().unwrap();
        dir.child("app").create_dir_all().unwrap();
        assert!(!root_trusted(
            &dir.path().join("cabin.toml"),
            &dir.path().join("app")
        ));
    }

    #[test]
    fn nested_workspace_errors_when_starting_inside_nested() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r#"[workspace]
members = ["nested"]
"#,
            )
            .unwrap();
        dir.child("nested/cabin.toml")
            .write_str(
                r"[workspace]
members = []
",
            )
            .unwrap();
        let err = discover_manifest(&dir.path().join("nested"))
            .expect_err("expected NestedWorkspaceDiscovery");
        match err {
            WorkspaceError::NestedWorkspaceDiscovery { nearest, outer } => {
                assert_eq!(nearest, dir.path().join("nested/cabin.toml"));
                assert_eq!(outer, dir.path().join("cabin.toml"));
            }
            other => panic!("expected NestedWorkspaceDiscovery, got {other:?}"),
        }
    }

    #[test]
    fn nested_workspace_errors_even_when_outer_does_not_list_nested() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str(
                r"[workspace]
members = []
",
            )
            .unwrap();
        dir.child("nested/cabin.toml")
            .write_str(
                r"[workspace]
members = []
",
            )
            .unwrap();
        let err = discover_manifest(&dir.path().join("nested"))
            .expect_err("expected NestedWorkspaceDiscovery");
        assert_matches!(err, WorkspaceError::NestedWorkspaceDiscovery { .. });
    }
}
