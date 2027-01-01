use camino::Utf8PathBuf;

use cabin_core::PackageName;
use vstd::prelude::*;

verus! {

/// Current `cabin.lock` schema version.  Bumping this requires a
/// migration path in [`crate::io`].
pub const LOCKFILE_VERSION: u32 = 1;

/// What `read` makes of the body of a lockfile of `version`.  `None`, and
/// so no diagnosis of the body, when Cabin does not read that version: a
/// later one may give the body another shape and meaning.
pub(crate) fn read_supported<T, F: FnOnce() -> T>(version: u32, read: F) -> (body: Option<T>)
    requires
        read.requires(()),
    ensures
        match body {
            Some(body) => version == LOCKFILE_VERSION && read.ensures((), body),
            None => version != LOCKFILE_VERSION,
        },
{
    if version == LOCKFILE_VERSION {
        Some(read())
    } else {
        None
    }
}

} // verus!

/// In-memory representation of a `cabin.lock`.
///
/// Constructed by [`crate::io::parse_lockfile_str`] / [`crate::io::read_lockfile`]
/// and serialized by [`crate::io::render_lockfile`] /
/// [`crate::io::write_lockfile`].  The lockfile only records resolved
/// **registry** dependencies - local path packages are intentionally
/// not included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    /// Schema version; [`crate::validate::validate`] accepts only
    /// [`LOCKFILE_VERSION`].
    pub version: u32,
    /// Resolved registry packages, in file order after parsing;
    /// [`crate::io::render_lockfile`] writes them sorted by name.
    pub packages: Vec<LockedPackage>,
    /// Active patch entries recorded for stale-detection under
    /// `--locked`.  Empty when no patch was active, and for a
    /// lockfile without a `[[patch]]` array.
    pub patches: Vec<LockedPatch>,
    /// Active source-replacement entries, recorded for the same
    /// reason.  Empty for projects with no replacements.
    pub source_replacements: Vec<LockedSourceReplacement>,
}

impl Lockfile {
    /// Look up a locked package by name.  Linear scan - typical
    /// lockfiles are small enough that this stays cheap.
    pub fn find(&self, name: &PackageName) -> Option<&LockedPackage> {
        self.packages.iter().find(|p| &p.name == name)
    }

    /// Whether the lockfile's recorded patch + source-replacement
    /// arrays equal the supplied active policy; `false` means the
    /// policy changed since the lockfile was written.  The
    /// comparison is order-sensitive: callers pass the active
    /// policy in [`crate::io::render_lockfile`] order (patches by
    /// package then version, replacements by `original`), and any
    /// other order reports stale.
    pub fn matches_patch_state(
        &self,
        active_patches: &[LockedPatch],
        active_source_replacements: &[LockedSourceReplacement],
    ) -> bool {
        active_patches == self.patches.as_slice()
            && active_source_replacements == self.source_replacements.as_slice()
    }
}

/// The only `source` value of a locked package.  The parser rejects
/// anything else, so the typed model carries no source field; the
/// renderer emits this constant verbatim.
pub const PACKAGE_SOURCE_INDEX: &str = "index";

/// The only patch `kind` value, for a patch by local path.  Same
/// contract as [`PACKAGE_SOURCE_INDEX`].
pub const PATCH_KIND_PATH: &str = "path";

/// One resolved package recorded in the lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: PackageName,
    pub version: semver::Version,
    /// Archive digest of the locked packaging revision, copied from
    /// the index.  Fetch materializes the revision it names and
    /// verifies the archive against it.  `None` when the index
    /// version lists no revisions, which cannot be materialized.
    pub checksum: Option<cabin_core::Checksum>,
    /// Names of other locked packages this one depends on.
    pub dependencies: Vec<PackageName>,
}

/// One active patch entry recorded for stale-detection under
/// `--locked`: package name, patched version, provenance, and the
/// path *as written* in the declaring file (relative to that
/// file's directory).  The serialized `kind` field is always
/// [`PATCH_KIND_PATH`], so the parser validates it and the model
/// omits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPatch {
    pub package: PackageName,
    pub version: semver::Version,
    pub provenance: String,
    pub path: Utf8PathBuf,
}

/// One active source-replacement entry recorded for the same
/// stale-detection reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedSourceReplacement {
    pub original: String,
    pub original_kind: LockedSourceLocatorKind,
    pub replacement: String,
    pub replacement_kind: LockedSourceLocatorKind,
    pub provenance: String,
}

/// Stable locator-kind label for the lockfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockedSourceLocatorKind {
    IndexPath,
    IndexUrl,
}

impl LockedSourceLocatorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LockedSourceLocatorKind::IndexPath => "index-path",
            LockedSourceLocatorKind::IndexUrl => "index-url",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    fn patch(name: &str, version: &str) -> LockedPatch {
        LockedPatch {
            package: pkg(name),
            version: ver(version),
            provenance: "manifest".into(),
            path: Utf8PathBuf::from("../").join(name),
        }
    }

    fn replacement(original: &str, replacement: &str) -> LockedSourceReplacement {
        LockedSourceReplacement {
            original: original.into(),
            original_kind: LockedSourceLocatorKind::IndexUrl,
            replacement: replacement.into(),
            replacement_kind: LockedSourceLocatorKind::IndexPath,
            provenance: "user-config".into(),
        }
    }

    #[test]
    fn matches_patch_state_returns_true_for_equal_slices() {
        let lock = Lockfile {
            version: LOCKFILE_VERSION,
            packages: Vec::new(),
            patches: vec![patch("fmt", "10.2.1")],
            source_replacements: vec![replacement("https://example.com/index", "../mirror")],
        };
        assert!(lock.matches_patch_state(
            &[patch("fmt", "10.2.1")],
            &[replacement("https://example.com/index", "../mirror")],
        ));
    }

    #[test]
    fn matches_patch_state_detects_added_patch() {
        let lock = Lockfile {
            version: LOCKFILE_VERSION,
            packages: Vec::new(),
            patches: Vec::new(),
            source_replacements: Vec::new(),
        };
        assert!(!lock.matches_patch_state(&[patch("fmt", "10.2.1")], &[]));
    }

    #[test]
    fn matches_patch_state_detects_removed_replacement() {
        let lock = Lockfile {
            version: LOCKFILE_VERSION,
            packages: Vec::new(),
            patches: Vec::new(),
            source_replacements: vec![replacement("https://example.com/index", "../mirror")],
        };
        assert!(!lock.matches_patch_state(&[], &[]));
    }

    #[test]
    fn matches_patch_state_is_order_sensitive() {
        let lock = Lockfile {
            version: LOCKFILE_VERSION,
            packages: Vec::new(),
            patches: vec![patch("a", "1.0.0"), patch("b", "1.0.0")],
            source_replacements: Vec::new(),
        };
        assert!(!lock.matches_patch_state(&[patch("b", "1.0.0"), patch("a", "1.0.0")], &[],));
    }
}
