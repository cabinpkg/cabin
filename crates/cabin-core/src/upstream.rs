//! Typed `[package.upstream]` provenance: the pinned upstream archive
//! a package's source tree is rebuilt from.
//!
//! A package that declares it is packaged as a recipe, which is
//! rebuilt from the pinned archive where it is fetched
//! (`docs/artifacts.md`, "Recipes") and by the registry's external
//! verification workflow (`docs/remote-registry.md`, "The verifier's
//! checks").  For a revision published with its whole source tree,
//! the declaration is inert metadata for consumers.
//!
//! The declaration is a pinned HTTPS archive, an algorithm-prefixed
//! checksum (`sha256:<hex>`), an optional single-component strip
//! prefix, and declarative file-to-file copy steps.  It is
//! *published* metadata, so the URL is restricted to credential-free
//! HTTPS and the archive format is declared explicitly instead of
//! inferred from the URL.

use std::collections::BTreeMap;
use std::fmt;

use camino::Utf8PathBuf;
use serde::de::{Deserializer, Error as _};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::checksum::Checksum;
use crate::userinfo::{redact_userinfo, url_contains_credentials};

/// Why an upstream declaration was rejected.  The messages are
/// user-facing sentences; `cabin-manifest` surfaces them with the
/// `[package.upstream]` field context attached.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UpstreamError {
    #[error("upstream url {value:?} is not a valid URL: {message}")]
    InvalidUrl { value: String, message: String },
    #[error("upstream url {value:?} must use the `https` scheme")]
    InsecureUrl { value: String },
    #[error("upstream url {value:?} must not embed credentials")]
    UrlWithCredentials { value: String },
    // Rendered through the shared [`crate::checksum::ChecksumError`]
    // sentence so the checksum grammar has exactly one normative
    // wording; the `upstream ` prefix supplies the field context.
    #[error("upstream {0}")]
    InvalidChecksum(crate::checksum::ChecksumError),
    #[error("unsupported upstream format {value:?}: expected \"tar.gz\" or \"zip\"")]
    UnsupportedFormat { value: String },
    #[error("upstream strip-prefix {value:?} must be a single non-empty relative path component")]
    InvalidStripPrefix { value: String },
    #[error(
        "upstream copy `{field}` path {value:?} must be a plain forward-slash relative path with \
         portable components (no `.` or `..` components, no `\\`)"
    )]
    UnsafeCopyPath { field: &'static str, value: String },
    #[error(
        "upstream copy `from` {from:?} and `to` {to:?} name the same file (paths are compared \
         case- and normalization-folded); a copy must name two different files"
    )]
    SelfReferentialCopy { from: String, to: String },
    #[error("too many upstream copy steps ({count}): at most {MAX_COPY_STEPS} are supported")]
    TooManyCopies { count: usize },
    #[error("upstream url is {len} bytes; at most {MAX_URL_BYTES} are supported")]
    UrlTooLong { len: usize },
    #[error(
        "upstream copy `from` path {value:?} prefixed with strip-prefix {prefix:?} exceeds the \
         {MAX_COPY_PATH_BYTES}-byte archive entry-path cap"
    )]
    PrefixedCopySourceTooLong { prefix: String, value: String },
    #[error(
        "upstream copy paths {first:?} and {second:?} collide under case or normalization folding (the package \
         archive rejects case conflicts); use byte-identical or distinct names"
    )]
    CaseCollidingCopies { first: String, second: String },
    #[error(
        "upstream copy paths {first:?} and {second:?} conflict: one is a parent directory of the \
         other, so both cannot name regular files"
    )]
    NestedCopyPaths { first: String, second: String },
    #[error(
        "upstream patch path {value:?} must be a plain forward-slash relative path with \
         portable components (no `.` or `..` components, no `\\`)"
    )]
    UnsafePatchPath { value: String },
    #[error("too many upstream patch files ({count}): at most {MAX_PATCH_FILES} are supported")]
    TooManyPatches { count: usize },
    #[error(
        "upstream patch path {patch:?} conflicts with {other:?}: patch files are excluded from \
         tree verification, so they must stay distinct from copy paths, other patch files, and \
         the root `cabin.toml` (paths are compared case- and normalization-folded, and one path must not be a \
         parent directory of the other)"
    )]
    ConflictingPatchPath { patch: String, other: String },
    #[error(
        "upstream empty-files path {value:?} must be a plain forward-slash relative path with \
         portable components (no `.` or `..` components, no `\\`)"
    )]
    UnsafeEmptyFilePath { value: String },
    #[error(
        "too many upstream empty-files entries ({count}): at most {MAX_EMPTY_FILES} are supported"
    )]
    TooManyEmptyFiles { count: usize },
    #[error(
        "upstream empty-files path {path:?} conflicts with {other:?}: an empty file is a new \
         file of the rebuilt tree, so it must stay distinct from copy paths, patch files, other \
         empty files, and the root `cabin.toml` (paths are compared case- and \
         normalization-folded, and one path must not be a parent directory of the other)"
    )]
    ConflictingEmptyFilePath { path: String, other: String },
    #[error("upstream copy to {to:?} declares an empty `fill` table; omit `fill` for a plain copy")]
    EmptyFill { to: String },
    #[error(
        "too many `fill` keys ({count}) in one upstream copy step: at most {MAX_FILL_KEYS} are \
         supported"
    )]
    TooManyFillKeys { count: usize },
    #[error(
        "upstream copy `fill` key {key:?} must be a C identifier (`[A-Za-z_][A-Za-z0-9_]*`) of at \
         most {MAX_FILL_KEY_BYTES} bytes"
    )]
    InvalidFillKey { key: String },
    #[error(
        "upstream copy `fill` value for {key:?} must be at most {MAX_FILL_VALUE_BYTES} bytes and \
         contain no NUL"
    )]
    InvalidFillValue { key: String },
}

/// Byte cap on the upstream URL's normalized serialization: a
/// practical bound (browsers and CDNs cap around here) far below
/// anything that could distress the verification workflow's process
/// argument limits.
pub const MAX_URL_BYTES: usize = 2048;

/// Cap on `[[package.upstream.copy]]` steps.  Copies duplicate bytes
/// out of the extracted upstream tree on the verifier's runner, so an
/// unbounded plan would be a disk-amplification lever; real recipes
/// need one or two steps (libpng's prebuilt config header).
pub const MAX_COPY_STEPS: usize = 16;

/// Cap on declared `patches` entries, matching [`MAX_COPY_STEPS`]:
/// real corrections need one or two patch files, and every declared
/// patch is a file the patch engine holds in memory.
pub const MAX_PATCH_FILES: usize = 16;

/// Cap on `empty-files` entries, matching [`MAX_COPY_STEPS`]: each is
/// a file and its directories created in the tree on the verifier's
/// runner, and real recipes need one or two (a generated `config.h`
/// whose values the manifest defines instead).
pub const MAX_EMPTY_FILES: usize = 16;

/// Byte cap on one declared patch file's contents.  Enforced at
/// packaging (against the on-disk file size) and during upstream
/// materialization, which the verifier runs too - so an over-cap
/// patch fails client-side rather than publishing and then being
/// terminally rejected.  Patches are small build-system and
/// portability corrections; an unbounded patch would be a memory
/// lever on whoever rebuilds the tree, since every declared patch's
/// bytes are held while it is applied.
pub const MAX_PATCH_BYTES: usize = 1024 * 1024;

/// Caps on one copy step's `fill` table: keys, key bytes, and string
/// value bytes.  The registry's 256 KiB metadata frame holds the tables
/// of [`MAX_COPY_STEPS`] steps at these caps when no byte needs a JSON
/// escape (about 230 KiB in the indented canonical document); escaped
/// text counts at its rendered length against that frame.  The longest
/// value a foundation port's configured header needs is about 30 bytes.
pub const MAX_FILL_KEYS: usize = 64;
pub const MAX_FILL_KEY_BYTES: usize = 64;
pub const MAX_FILL_VALUE_BYTES: usize = 128;

/// Declared container format of the pinned upstream archive.  The
/// set matches what foundation-port recipes need today; anything
/// else is rejected at parse time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFormat {
    TarGz,
    Zip,
}

impl UpstreamFormat {
    /// The manifest / metadata string form (`"tar.gz"` / `"zip"`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TarGz => "tar.gz",
            Self::Zip => "zip",
        }
    }

    /// Parse the manifest / metadata string form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tar.gz" => Some(Self::TarGz),
            "zip" => Some(Self::Zip),
            _ => None,
        }
    }
}

impl fmt::Display for UpstreamFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One declarative file placement applied to the extracted upstream
/// tree: copy `from` to `to`, both validated non-empty safe relative
/// paths so neither can escape the source root.  A static
/// file-to-file copy, never a build script or codegen hook; with a
/// `fill` table, `from` is a template whose placeholders take the
/// table's literal values (`cabin-artifact` does the substitution).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpstreamCopy {
    from: Utf8PathBuf,
    to: Utf8PathBuf,
    /// Empty for a plain copy; never empty once declared
    /// ([`UpstreamCopy::with_fill`]), so absence round-trips.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fill: BTreeMap<String, FillValue>,
}

/// One `fill` value: a string substituted verbatim, or a boolean that
/// turns a `#cmakedefine` on or off and is a `#cmakedefine01`'s 1 or 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum FillValue {
    String(String),
    Bool(bool),
}

impl<'de> Deserialize<'de> for FillValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = FillValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or a boolean")
            }
            fn visit_bool<E>(self, value: bool) -> Result<FillValue, E> {
                Ok(FillValue::Bool(value))
            }
            fn visit_str<E>(self, value: &str) -> Result<FillValue, E> {
                Ok(FillValue::String(value.to_owned()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl UpstreamCopy {
    /// Validate one copy step.
    ///
    /// # Errors
    /// Returns [`UpstreamError::UnsafeCopyPath`] when either path is
    /// not a plain portable forward-slash relative path, and
    /// [`UpstreamError::SelfReferentialCopy`] when `from` and `to`
    /// name the same file.
    pub fn new(from: String, to: String) -> Result<Self, UpstreamError> {
        let from = safe_copy_path("from", from)?;
        let to = safe_copy_path("to", to)?;
        // With `.` components and `\` rejected, case-folded string
        // equality is path-aliasing equality (the extracted tree
        // holds no symlinks - the extractor skips them).  An exact
        // self-copy is at best a no-op and `fs::copy(p, p)` actually
        // truncates the file; a case-folded pair materializes a case
        // conflict the packaging walk rejects.  Either way the
        // declaration could never verify, so it is a parse error.
        // `collision_fold` is the archive's conflict rule.
        if collision_fold(from.as_str()) == collision_fold(to.as_str()) {
            return Err(UpstreamError::SelfReferentialCopy {
                from: from.into_string(),
                to: to.into_string(),
            });
        }
        Ok(Self {
            from,
            to,
            fill: BTreeMap::new(),
        })
    }

    /// Make the step fill `from`'s placeholders from `fill`.
    ///
    /// # Errors
    /// [`UpstreamError::EmptyFill`], [`UpstreamError::TooManyFillKeys`],
    /// [`UpstreamError::InvalidFillKey`] for a key that is not a C
    /// identifier of at most [`MAX_FILL_KEY_BYTES`] bytes, or
    /// [`UpstreamError::InvalidFillValue`] for a string value over
    /// [`MAX_FILL_VALUE_BYTES`] bytes or holding a NUL.
    pub fn with_fill(self, fill: BTreeMap<String, FillValue>) -> Result<Self, UpstreamError> {
        if fill.is_empty() {
            return Err(UpstreamError::EmptyFill {
                to: self.to.into_string(),
            });
        }
        if fill.len() > MAX_FILL_KEYS {
            return Err(UpstreamError::TooManyFillKeys { count: fill.len() });
        }
        for (key, value) in &fill {
            let identifier = key.len() <= MAX_FILL_KEY_BYTES
                && key.bytes().enumerate().all(|(index, byte)| {
                    byte == b'_'
                        || byte.is_ascii_alphabetic()
                        || (index > 0 && byte.is_ascii_digit())
                });
            if !identifier || key.is_empty() {
                return Err(UpstreamError::InvalidFillKey { key: key.clone() });
            }
            if let FillValue::String(value) = value
                && (value.len() > MAX_FILL_VALUE_BYTES || value.contains('\0'))
            {
                return Err(UpstreamError::InvalidFillValue { key: key.clone() });
            }
        }
        Ok(Self { fill, ..self })
    }

    #[must_use]
    pub fn from(&self) -> &camino::Utf8Path {
        &self.from
    }

    #[must_use]
    pub fn to(&self) -> &camino::Utf8Path {
        &self.to
    }

    /// The declared `fill` table, empty for a plain copy.
    #[must_use]
    pub fn fill(&self) -> &BTreeMap<String, FillValue> {
        &self.fill
    }
}

/// Byte cap on a whole copy path, matching the published-archive
/// entry-path cap; a longer path could never name an archive entry.
const MAX_COPY_PATH_BYTES: usize = 256;

/// Byte cap on one copy-path component: Linux `NAME_MAX`.  A longer
/// component cannot be materialized on the verifier's filesystem, so
/// the copy could only ever fail operationally.
const MAX_COPY_COMPONENT_BYTES: usize = 255;

/// Copy paths are the canonical forward-slash spelling of files in
/// the rebuilt tree, so anything the archive path rules would
/// reject - an overlong path, any non-canonical
/// alias (`./a`), a backslash, or a `.`/`..`/empty component - is
/// rejected here too.  A looser rule would only produce declarations
/// that can never be rebuilt.
fn safe_copy_path(field: &'static str, value: String) -> Result<Utf8PathBuf, UpstreamError> {
    if !is_safe_archive_path(&value) {
        return Err(UpstreamError::UnsafeCopyPath { field, value });
    }
    Ok(Utf8PathBuf::from(value))
}

/// Fold a path for collision comparison: canonical decomposition
/// (NFD), Unicode lowercasing, uppercasing and lowercasing again,
/// then NFC.  The one fold every collision check of archive, patch
/// and copy paths compares names by.  It equates the spellings a
/// default macOS file system gives one file while Linux keeps two,
/// which a tree could never extract the same on both:
///
/// - `README` and `readme`: lowercasing.
/// - `\u{17f}` (long s) and `s`, `\u{df}` and `ss`, `\u{3c2}` (final
///   sigma) and `\u{3c3}`, `\u{fb01}` and `fi`: uppercasing gives each
///   pair one spelling, which the last lowercasing spells in lowercase.
///   The first lowercasing is for `\u{1e9e}` (capital sharp s), which
///   uppercases to `SS` only once it is `\u{df}`.
/// - a composed and a decomposed `\u{e9}`: normalization.  Decomposed
///   first, so that the spellings of one name enter the case mappings
///   as one string of letters and marks (uppercasing turns the
///   combining `\u{345}` into a letter where it then stands, and a
///   composed letter holds it ahead of a following accent); composed
///   last, so that the key is normalized whatever the mappings leave.
///
/// The rule is lexical, not a model of that file system: it also
/// equates dotless `\u{131}` with `i`, which macOS keeps apart.
#[must_use]
pub fn collision_fold(value: &str) -> String {
    let folded = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(value)
        .to_lowercase()
        .to_uppercase()
        .to_lowercase();
    match icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(&folded) {
        std::borrow::Cow::Borrowed(_) => folded,
        std::borrow::Cow::Owned(normalized) => normalized,
    }
}

/// Validate the declared patch list against the copy plan.  A patch
/// file is a publisher-authored file placed in the rebuilt tree at
/// its own path, so any collision - byte-identical,
/// case-folded, normalization-folded, or nesting - with a copy plan
/// path, another patch, or the root manifest is ambiguous or a
/// guaranteed conflict no archive can satisfy.  Unlike copies, byte-identical repeats
/// are rejected too: applying the same patch twice deterministically
/// fails its context match, and a patch aliasing a copy path would
/// leave that path's bytes unverified.
///
/// `plan_paths` is the flat list of every copy step's `from` then
/// `to`.
///
/// # Errors
/// [`UpstreamError::TooManyPatches`], [`UpstreamError::UnsafePatchPath`],
/// or [`UpstreamError::ConflictingPatchPath`].
fn validate_patch_plan(patches: &[String], plan_paths: &[&str]) -> Result<(), UpstreamError> {
    if patches.len() > MAX_PATCH_FILES {
        return Err(UpstreamError::TooManyPatches {
            count: patches.len(),
        });
    }
    for value in patches {
        if !is_safe_archive_path(value) {
            return Err(UpstreamError::UnsafePatchPath {
                value: value.clone(),
            });
        }
    }
    if let Some((patch, other)) = first_conflict(patches, plan_paths) {
        return Err(UpstreamError::ConflictingPatchPath {
            patch: patch.to_owned(),
            other: other.to_owned(),
        });
    }
    Ok(())
}

/// The first path of `placed` that aliases or nests, under
/// [`collision_fold`], with a later entry of `placed`, a path of
/// `others`, or the root manifest, paired with that path.  `placed`
/// are files put in the rebuilt tree at their own paths, so a
/// byte-identical repeat conflicts too.
fn first_conflict<'a>(placed: &'a [String], others: &[&'a str]) -> Option<(&'a str, &'a str)> {
    for (index, path) in placed.iter().enumerate() {
        let folded = collision_fold(path);
        let rest = placed[index + 1..]
            .iter()
            .map(String::as_str)
            .chain(others.iter().copied())
            .chain(std::iter::once("cabin.toml"));
        for other in rest {
            let other_folded = collision_fold(other);
            if folded == other_folded
                || other_folded.starts_with(&format!("{folded}/"))
                || folded.starts_with(&format!("{other_folded}/"))
            {
                return Some((path, other));
            }
        }
    }
    None
}

/// The shared shape rule for copy, patch, and empty-file paths: all
/// are canonical forward-slash spellings of tree entries, so all are
/// bound by the same structural and portability limits.  Public so
/// the unified-diff engine (`cabin-artifact`) holds the file paths
/// inside patch hunks to the same rule the declaration obeys.
#[must_use]
pub fn is_safe_archive_path(value: &str) -> bool {
    value.len() <= MAX_COPY_PATH_BYTES
        && cabin_fs::path::is_portable_file_path(value, MAX_COPY_COMPONENT_BYTES)
}

/// Validated `[package.upstream]` declaration.  Constructed only
/// through [`UpstreamProvenance::new`] and
/// [`UpstreamProvenance::with_empty_files`], so a value in hand always
/// satisfies the invariants: a credential-free HTTPS URL, a
/// `sha256:`-prefixed 64-character lowercase-hex checksum, a
/// supported archive format, an optional single-component strip
/// prefix, safe relative copy paths, safe patch paths distinct
/// from every copy path, and safe empty-file paths distinct from both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamProvenance {
    url: Url,
    checksum: Checksum,
    format: UpstreamFormat,
    strip_prefix: Option<String>,
    copies: Vec<UpstreamCopy>,
    patches: Vec<Utf8PathBuf>,
    empty_files: Vec<Utf8PathBuf>,
}

impl UpstreamProvenance {
    /// Validate a raw upstream declaration.
    ///
    /// # Errors
    /// Returns the first failing [`UpstreamError`]: an unparsable,
    /// overlong, non-HTTPS, or credential-bearing `url`; a `checksum`
    /// that is not `sha256:` followed by 64 lowercase hex characters; a
    /// `format` other than `"tar.gz"` / `"zip"`; a `strip_prefix`
    /// that is not a single non-empty portable path component; more
    /// than [`MAX_COPY_STEPS`] copies, a prefixed copy source over the
    /// archive entry-path cap, or copy paths that collide under
    /// folding or nest; or more than [`MAX_PATCH_FILES`] patches, or a
    /// `patches` entry that is unsafe or conflicts with a copy path,
    /// another patch, or the root manifest.
    pub fn new(
        url: &str,
        checksum: &str,
        format: &str,
        strip_prefix: Option<String>,
        copies: Vec<UpstreamCopy>,
        patches: Vec<String>,
    ) -> Result<Self, UpstreamError> {
        let parsed = Url::parse(url).map_err(|err| UpstreamError::InvalidUrl {
            value: redact_userinfo(url),
            message: err.to_string(),
        })?;
        // Checked on the normalized serialization (what metadata
        // carries and the verification workflow passes to curl).
        if parsed.as_str().len() > MAX_URL_BYTES {
            return Err(UpstreamError::UrlTooLong {
                len: parsed.as_str().len(),
            });
        }
        if parsed.scheme() != "https" {
            return Err(UpstreamError::InsecureUrl {
                value: redact_userinfo(url),
            });
        }
        if url_contains_credentials(url) {
            return Err(UpstreamError::UrlWithCredentials {
                value: redact_userinfo(url),
            });
        }
        let checksum = Checksum::parse(checksum).map_err(UpstreamError::InvalidChecksum)?;
        let format =
            UpstreamFormat::parse(format).ok_or_else(|| UpstreamError::UnsupportedFormat {
                value: format.to_owned(),
            })?;
        // The prefix must be a component the extractor could accept
        // on a raw archive path: the extractor's length and
        // portability checks run on the *unstripped* entry path, so
        // an overlong or Windows-hostile prefix (`con`, a trailing
        // dot) could only ever produce `upstream_archive_invalid` at
        // verification time - reject it at declaration time instead.
        // The length bound leaves room for the shortest possible
        // child (`/` plus one byte) under the archive entry-path
        // cap; a longer prefix admits no entry at all.
        if let Some(prefix) = &strip_prefix
            && (!cabin_fs::path::is_safe_single_component(prefix)
                || prefix.len() > MAX_COPY_PATH_BYTES - 2
                || cabin_fs::path::component_portability(prefix).is_some())
        {
            return Err(UpstreamError::InvalidStripPrefix {
                value: prefix.clone(),
            });
        }
        if copies.len() > MAX_COPY_STEPS {
            return Err(UpstreamError::TooManyCopies {
                count: copies.len(),
            });
        }
        // A copy's `from` must exist in the archive, where the
        // extractor caps the *unstripped* entry path - prefix, `/`,
        // and `from` together - at the archive path limit.  A
        // combination over it could only ever reject at
        // verification time.
        if let Some(prefix) = &strip_prefix {
            for step in &copies {
                if prefix.len() + 1 + step.from().as_str().len() > MAX_COPY_PATH_BYTES {
                    return Err(UpstreamError::PrefixedCopySourceTooLong {
                        prefix: prefix.clone(),
                        value: step.from().as_str().to_owned(),
                    });
                }
            }
        }
        // Every plan path - each step's `from` and `to` - must name a
        // regular file in one tree the packaging walk would accept,
        // so any pair that folds together without being
        // byte-identical (the archive's case-conflict rule), or
        // where one is a component-prefix parent of the other (a
        // path cannot be both a file and a directory), is a
        // guaranteed dead end no archive can satisfy.
        // Byte-identical spellings stay legal: duplicate `to`s mean
        // the later step deterministically wins, an exact
        // `to == from` chain reads the previously placed file, and
        // repeated `from`s read one source twice.
        let plan_paths: Vec<&str> = copies
            .iter()
            .flat_map(|step| [step.from().as_str(), step.to().as_str()])
            .collect();
        for (index, first) in plan_paths.iter().enumerate() {
            for second in &plan_paths[index + 1..] {
                if first == second {
                    continue;
                }
                let (first_folded, second_folded) = (collision_fold(first), collision_fold(second));
                if first_folded == second_folded {
                    return Err(UpstreamError::CaseCollidingCopies {
                        first: (*first).to_owned(),
                        second: (*second).to_owned(),
                    });
                }
                if second_folded.starts_with(&format!("{first_folded}/"))
                    || first_folded.starts_with(&format!("{second_folded}/"))
                {
                    return Err(UpstreamError::NestedCopyPaths {
                        first: (*first).to_owned(),
                        second: (*second).to_owned(),
                    });
                }
            }
        }
        validate_patch_plan(&patches, &plan_paths)?;
        Ok(Self {
            url: parsed,
            checksum,
            format,
            strip_prefix,
            copies,
            patches: patches.into_iter().map(Utf8PathBuf::from).collect(),
            empty_files: Vec::new(),
        })
    }

    /// Declare the files the tree gains with zero bytes after the
    /// copy steps (`empty-files`), replacing any declared before.
    ///
    /// # Errors
    /// More than [`MAX_EMPTY_FILES`] entries, an entry that is not a
    /// safe portable path, or one that aliases or nests with another
    /// entry, a copy path, a patch file, or the root manifest.
    pub fn with_empty_files(mut self, empty_files: Vec<String>) -> Result<Self, UpstreamError> {
        if empty_files.len() > MAX_EMPTY_FILES {
            return Err(UpstreamError::TooManyEmptyFiles {
                count: empty_files.len(),
            });
        }
        if let Some(value) = empty_files
            .iter()
            .find(|value| !is_safe_archive_path(value))
        {
            return Err(UpstreamError::UnsafeEmptyFilePath {
                value: value.clone(),
            });
        }
        let others: Vec<&str> = self
            .copies
            .iter()
            .flat_map(|step| [step.from().as_str(), step.to().as_str()])
            .chain(self.patches.iter().map(|patch| patch.as_str()))
            .collect();
        if let Some((path, other)) = first_conflict(&empty_files, &others) {
            return Err(UpstreamError::ConflictingEmptyFilePath {
                path: path.to_owned(),
                other: other.to_owned(),
            });
        }
        self.empty_files = empty_files.into_iter().map(Utf8PathBuf::from).collect();
        Ok(self)
    }

    #[must_use]
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Algorithm-prefixed checksum claim, exactly as manifests and
    /// metadata carry it ([`Checksum::as_str`] is the serialized
    /// spelling, [`Checksum::hex`] the bare digest comparisons use).
    #[must_use]
    pub fn checksum(&self) -> &Checksum {
        &self.checksum
    }

    #[must_use]
    pub fn format(&self) -> UpstreamFormat {
        self.format
    }

    /// Single directory component stripped from every archive entry;
    /// `None` means the archive root is the source root.
    #[must_use]
    pub fn strip_prefix(&self) -> Option<&str> {
        self.strip_prefix.as_deref()
    }

    /// Declared copy steps, in declaration order (applied in order,
    /// so a later step deterministically wins a conflicting `to`).
    #[must_use]
    pub fn copies(&self) -> &[UpstreamCopy] {
        &self.copies
    }

    /// Declared patch files, in declaration order (applied in order,
    /// after every copy step).  Each names a unified-diff file inside
    /// the published package tree.
    #[must_use]
    pub fn patches(&self) -> &[Utf8PathBuf] {
        &self.patches
    }

    /// Declared empty files, in declaration order: each a path the
    /// tree gains with zero bytes after the copy steps and before the
    /// patches.
    #[must_use]
    pub fn empty_files(&self) -> &[Utf8PathBuf] {
        &self.empty_files
    }
}

/// Wire shape shared by the manifest-adjacent JSON surfaces (canonical
/// metadata, index entries).  Field order is serialization order; the
/// key names match the `[package.upstream]` manifest spelling.
#[derive(Serialize)]
struct WireUpstream<'a> {
    url: &'a str,
    checksum: &'a str,
    format: &'a str,
    #[serde(rename = "strip-prefix", skip_serializing_if = "Option::is_none")]
    strip_prefix: Option<&'a str>,
    // `patches` and `empty-files` precede `copy` because the TOML
    // spelling forces the same layout: a plain key must appear before
    // the `[[package.upstream.copy]]` array-of-tables sections.
    #[serde(skip_serializing_if = "<[Utf8PathBuf]>::is_empty")]
    patches: &'a [Utf8PathBuf],
    #[serde(
        rename = "empty-files",
        skip_serializing_if = "<[Utf8PathBuf]>::is_empty"
    )]
    empty_files: &'a [Utf8PathBuf],
    #[serde(skip_serializing_if = "<[UpstreamCopy]>::is_empty")]
    copy: &'a [UpstreamCopy],
}

impl Serialize for UpstreamProvenance {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WireUpstream {
            url: self.url.as_str(),
            checksum: self.checksum.as_str(),
            format: self.format.as_str(),
            strip_prefix: self.strip_prefix(),
            patches: &self.patches,
            empty_files: &self.empty_files,
            copy: &self.copies,
        }
        .serialize(serializer)
    }
}

/// Raw deserialization mirror.  `deny_unknown_fields` keeps unknown
/// future syntax a parse error on every read surface (index entries,
/// stored registry metadata) exactly as the manifest parser does.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUpstream {
    url: String,
    checksum: String,
    format: String,
    #[serde(default, rename = "strip-prefix")]
    strip_prefix: Option<String>,
    #[serde(default)]
    patches: Vec<String>,
    #[serde(default, rename = "empty-files")]
    empty_files: Vec<String>,
    #[serde(default)]
    copy: Vec<RawCopy>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCopy {
    from: String,
    to: String,
    #[serde(default)]
    fill: Option<BTreeMap<String, FillValue>>,
}

impl<'de> Deserialize<'de> for UpstreamProvenance {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawUpstream::deserialize(deserializer)?;
        let copies = raw
            .copy
            .into_iter()
            .map(|step| {
                let copy = UpstreamCopy::new(step.from, step.to)?;
                match step.fill {
                    Some(fill) => copy.with_fill(fill),
                    None => Ok(copy),
                }
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(D::Error::custom)?;
        Self::new(
            &raw.url,
            &raw.checksum,
            &raw.format,
            raw.strip_prefix,
            copies,
            raw.patches,
        )
        .and_then(|upstream| upstream.with_empty_files(raw.empty_files))
        .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collision_fold_equates_the_spellings_a_case_insensitive_file_system_does() {
        // Each pair is one file on a default macOS (APFS) volume.
        for (one, other) in [
            ("README", "readme"),
            ("\u{17f}.c", "s.c"),
            ("stra\u{df}e.c", "STRASSE.c"),
            ("\u{1e9e}.c", "ss.c"),
            ("\u{3c2}.c", "\u{3c3}.c"),
            ("\u{fb01}le.c", "file.c"),
            ("\u{e9}.c", "e\u{301}.c"),
            // One name: the marks in either order.
            ("a\u{345}\u{301}.c", "a\u{301}\u{345}.c"),
            // One name in two cases, which only compose differently.
            ("\u{386}\u{301}\u{345}.c", "\u{3ac}\u{301}\u{345}.c"),
            ("\u{df}\u{301}.c", "s\u{15b}.c"),
        ] {
            assert_eq!(collision_fold(one), collision_fold(other), "{one} {other}");
        }
        assert_ne!(collision_fold("e.c"), collision_fold("\u{e9}.c"));
        assert_eq!(collision_fold("Src/Main.CC"), "src/main.cc");
    }
    use std::assert_matches;

    const SHA: &str = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    const CHECKSUM: &str =
        "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    const URL: &str = "https://example.com/library-1.2.3.tar.gz";

    fn valid() -> UpstreamProvenance {
        UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            Some("library-1.2.3".into()),
            Vec::new(),
            Vec::new(),
        )
        .unwrap()
    }

    #[test]
    fn accepts_a_valid_declaration() {
        let upstream = valid();
        assert_eq!(upstream.url().as_str(), URL);
        assert_eq!(upstream.checksum().as_str(), CHECKSUM);
        assert_eq!(upstream.checksum().hex(), SHA);
        assert_eq!(upstream.format(), UpstreamFormat::TarGz);
        assert_eq!(upstream.strip_prefix(), Some("library-1.2.3"));
        assert!(upstream.copies().is_empty());
    }

    #[test]
    fn rejects_non_https_urls() {
        for url in [
            "http://example.com/lib.tar.gz",
            "ftp://example.com/lib.tar.gz",
            "file:///tmp/lib.tar.gz",
        ] {
            let err =
                UpstreamProvenance::new(url, CHECKSUM, "tar.gz", None, Vec::new(), Vec::new())
                    .unwrap_err();
            assert_matches!(err, UpstreamError::InsecureUrl { .. }, "{url}: {err:?}");
        }
    }

    #[test]
    fn rejects_urls_with_credentials() {
        for url in [
            "https://user@example.com/lib.tar.gz",
            "https://user:secret@example.com/lib.tar.gz",
            r"https://DOMAIN\user:secret@example.com/lib.tar.gz",
        ] {
            let err =
                UpstreamProvenance::new(url, CHECKSUM, "tar.gz", None, Vec::new(), Vec::new())
                    .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UrlWithCredentials { .. },
                "{url}: {err:?}"
            );
        }
    }

    #[test]
    fn a_refused_url_is_shown_without_its_credentials() {
        for url in [
            "https://user:secret@example.com/lib.tar.gz",
            "http://user:secret@example.com/lib.tar.gz",
            "https://user:secret@not a host/lib.tar.gz",
        ] {
            let err =
                UpstreamProvenance::new(url, CHECKSUM, "tar.gz", None, Vec::new(), Vec::new())
                    .unwrap_err();
            assert!(!format!("{err} {err:?}").contains("secret"), "{err:?}");
        }
    }

    #[test]
    fn rejects_unparsable_url() {
        let err = UpstreamProvenance::new(
            "::not a url::",
            CHECKSUM,
            "tar.gz",
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap_err();
        assert_matches!(err, UpstreamError::InvalidUrl { .. });
    }

    #[test]
    fn rejects_bad_checksums() {
        for checksum in [
            // A bare digest carries no algorithm.
            SHA,
            "sha256:deadbeef",
            &format!("sha512:{SHA}"),
            &format!("sha256:{}", SHA.to_uppercase()),
            &format!("sha256:g{}", &SHA[1..]),
            &format!("SHA256:{SHA}"),
            &format!("sha256:sha256:{SHA}"),
            &format!(" sha256:{SHA}"),
            "sha256:",
            "",
        ] {
            let err =
                UpstreamProvenance::new(URL, checksum, "tar.gz", None, Vec::new(), Vec::new())
                    .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::InvalidChecksum(_),
                "{checksum:?}: {err:?}"
            );
        }
        // The wrapped diagnostic is the field context plus the shared
        // checksum sentence.
        let err =
            UpstreamProvenance::new(URL, "sha256:zzz", "tar.gz", None, Vec::new(), Vec::new())
                .unwrap_err();
        assert_eq!(
            err.to_string(),
            "upstream checksum \"sha256:zzz\" must be `sha256:` followed by 64 lowercase \
             hexadecimal characters (sha256 is the only supported algorithm)"
        );
    }

    #[test]
    fn rejects_unsupported_formats() {
        for format in ["tar.xz", "tar.bz2", "7z", "rar", ""] {
            let err = UpstreamProvenance::new(URL, CHECKSUM, format, None, Vec::new(), Vec::new())
                .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UnsupportedFormat { .. },
                "{format:?}: {err:?}"
            );
        }
    }

    #[test]
    fn accepts_zip_format() {
        let upstream =
            UpstreamProvenance::new(URL, CHECKSUM, "zip", None, Vec::new(), Vec::new()).unwrap();
        assert_eq!(upstream.format(), UpstreamFormat::Zip);
    }

    #[test]
    fn rejects_bad_strip_prefixes() {
        for prefix in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            // Shapes the extractor's raw-path checks could never
            // accept: a component too long to admit any child entry
            // under the 256-byte raw-path cap, a device name, a
            // trailing dot.
            &"a".repeat(255),
            "con",
            "lib.",
        ] {
            let err = UpstreamProvenance::new(
                URL,
                CHECKSUM,
                "tar.gz",
                Some(prefix.into()),
                Vec::new(),
                Vec::new(),
            )
            .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::InvalidStripPrefix { .. },
                "{prefix:?}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_unsafe_copy_paths() {
        for (from, to, field) in [
            ("../escape", "conf.h", "from"),
            ("/etc/passwd", "conf.h", "from"),
            ("", "conf.h", "from"),
            // Non-canonical aliases and platform-hostile shapes: the
            // path is a comparison key against published archive
            // entries, which are canonical forward-slash portable
            // paths, so these could never verify.
            ("./scripts/conf.prebuilt", "conf.h", "from"),
            (".", "conf.h", "from"),
            ("a\\b", "conf.h", "from"),
            ("a//b", "conf.h", "from"),
            ("scripts/conf.prebuilt", "../escape", "to"),
            ("scripts/conf.prebuilt", "/abs", "to"),
            ("scripts/conf.prebuilt", "", "to"),
            ("scripts/conf.prebuilt", "conf.h.", "to"),
            ("scripts/conf.prebuilt", "con", "to"),
        ] {
            let err = UpstreamCopy::new(from.into(), to.into()).unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UnsafeCopyPath { field: f, .. } if f == field,
                "{from:?} -> {to:?}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_overlong_copy_paths() {
        // A 256-byte component exceeds `NAME_MAX`; a >256-byte path
        // exceeds the archive entry-path cap.  Both could only ever
        // fail at verification time, so they are parse errors.
        let long_component = "a".repeat(256);
        let long_path = format!("{}/{}", "d".repeat(200), "f".repeat(60));
        for path in [long_component, long_path] {
            let err = UpstreamCopy::new(path.clone(), "conf.h".into()).unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UnsafeCopyPath { field: "from", .. },
                "{path:?}: {err:?}"
            );
        }
        // The bounds themselves are inclusive.
        UpstreamCopy::new("a".repeat(255), "conf.h".into()).unwrap();
    }

    #[test]
    fn rejects_overlong_urls() {
        let url = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        let err = UpstreamProvenance::new(&url, CHECKSUM, "tar.gz", None, Vec::new(), Vec::new())
            .unwrap_err();
        assert_matches!(err, UpstreamError::UrlTooLong { .. });
    }

    #[test]
    fn rejects_copy_source_overlong_under_the_strip_prefix() {
        // 200-byte prefix + `/` + 60-byte `from` = 261 bytes of raw
        // archive path: over the extractor's entry-path cap even
        // though each part is individually valid.
        let copy = UpstreamCopy::new("f".repeat(60), "conf.h".into()).unwrap();
        let err = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            Some("p".repeat(200)),
            vec![copy.clone()],
            Vec::new(),
        )
        .unwrap_err();
        assert_matches!(err, UpstreamError::PrefixedCopySourceTooLong { .. });
        // Without the prefix the same step is fine.
        UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, vec![copy], Vec::new()).unwrap();
    }

    #[test]
    fn rejects_self_referential_copies() {
        // Exact and case-folded pairs: the latter aliases on a
        // case-insensitive filesystem and materializes a case
        // conflict on a case-sensitive one - never verifiable.
        for (from, to) in [("config.h", "config.h"), ("README", "readme")] {
            let err = UpstreamCopy::new(from.into(), to.into()).unwrap_err();
            assert_matches!(
                err,
                UpstreamError::SelfReferentialCopy { .. },
                "{from:?} -> {to:?}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_case_colliding_copy_steps() {
        // Any two plan paths that fold together - `to` vs `to`,
        // `to` vs `from`, `from` vs `from` - materialize a
        // guaranteed case conflict on the verifier.
        let cases = [
            (("a", "README"), ("b", "readme")),
            (("a", "Scripts/x"), ("scripts/X", "b")),
            (("README", "a"), ("readme", "b")),
        ];
        for ((from1, to1), (from2, to2)) in cases {
            let copies = vec![
                UpstreamCopy::new(from1.into(), to1.into()).unwrap(),
                UpstreamCopy::new(from2.into(), to2.into()).unwrap(),
            ];
            let err = UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, copies, Vec::new())
                .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::CaseCollidingCopies { .. },
                "{from1}->{to1} + {from2}->{to2}: {err:?}"
            );
        }
        // Byte-identical spellings stay legal: duplicate `to`s are
        // last-wins, and an exact `to == from` chain is a valid
        // read-after-place sequence.
        let copies = vec![
            UpstreamCopy::new("a".into(), "config.h".into()).unwrap(),
            UpstreamCopy::new("b".into(), "config.h".into()).unwrap(),
            UpstreamCopy::new("config.h".into(), "other.h".into()).unwrap(),
        ];
        UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, copies, Vec::new()).unwrap();
    }

    #[test]
    fn rejects_nested_copy_plan_paths() {
        // A plan path that is a parent directory of another can
        // never verify: one wants a regular file where the other
        // needs a directory.  Covers to/to, from/to, and same-step
        // from/to nesting.
        let cases = [
            (("a", "generated"), ("b", "generated/config.h")),
            (("nested/src.h", "a"), ("b", "Nested")),
            (("lib", "lib/copy.h"), ("x", "y")),
        ];
        for ((from1, to1), (from2, to2)) in cases {
            let copies = vec![
                UpstreamCopy::new(from1.into(), to1.into()).unwrap(),
                UpstreamCopy::new(from2.into(), to2.into()).unwrap(),
            ];
            let err = UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, copies, Vec::new())
                .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::NestedCopyPaths { .. },
                "{from1}->{to1} + {from2}->{to2}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_too_many_copies() {
        let copies: Vec<UpstreamCopy> = (0..=MAX_COPY_STEPS)
            .map(|i| UpstreamCopy::new(format!("src/{i}.h"), format!("{i}.h")).unwrap())
            .collect();
        let err =
            UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, copies, Vec::new()).unwrap_err();
        assert_matches!(err, UpstreamError::TooManyCopies { .. });
    }

    #[test]
    fn accepts_a_patch_declaration() {
        let upstream = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            None,
            Vec::new(),
            vec![
                "patches/0001-fix-msvc-build.patch".into(),
                "patches/0002-portability.patch".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            upstream.patches(),
            [
                Utf8PathBuf::from("patches/0001-fix-msvc-build.patch"),
                Utf8PathBuf::from("patches/0002-portability.patch"),
            ]
        );
    }

    #[test]
    fn rejects_unsafe_patch_paths() {
        for path in [
            "",
            "../escape.patch",
            "/abs.patch",
            "./patches/a.patch",
            "patches//a.patch",
            "patches\\a.patch",
            "patches/a.patch.",
            "con",
            &"a".repeat(257),
        ] {
            let err = UpstreamProvenance::new(
                URL,
                CHECKSUM,
                "tar.gz",
                None,
                Vec::new(),
                vec![path.to_owned()],
            )
            .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UnsafePatchPath { .. },
                "{path:?}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_too_many_patches() {
        let patches: Vec<String> = (0..=MAX_PATCH_FILES)
            .map(|i| format!("patches/{i}.patch"))
            .collect();
        let err = UpstreamProvenance::new(URL, CHECKSUM, "tar.gz", None, Vec::new(), patches)
            .unwrap_err();
        assert_matches!(err, UpstreamError::TooManyPatches { .. });
    }

    #[test]
    fn rejects_conflicting_patch_paths() {
        // Duplicate, case-folded, and nesting conflicts against other
        // patches, copy plan paths (`from` and `to`), and the root
        // manifest are all guaranteed dead ends: a patch file is
        // placed in the tree as it is, so an alias would replace
        // another file's bytes or materialize a case conflict.
        let copy = || UpstreamCopy::new("scripts/config.h.prebuilt".into(), "config.h".into());
        let cases: &[(&[&str], &[&str])] = &[
            (&["patches/a.patch", "patches/a.patch"], &[]),
            (&["patches/a.patch", "Patches/A.PATCH"], &[]),
            // Composed vs decomposed spellings of one name: two
            // entries on Linux, one file on macOS's
            // normalization-insensitive lookups - the collision fold
            // must catch them like the case pair above.
            (
                &["patches/\u{e9}toile.patch", "patches/e\u{301}toile.patch"],
                &[],
            ),
            (&["patches/stra\u{df}e.patch", "patches/strasse.patch"], &[]),
            (&["patches", "patches/a.patch"], &[]),
            (&["config.h"], &["copy"]),
            (&["Config.H"], &["copy"]),
            (&["scripts"], &["copy"]),
            (&["scripts/config.h.prebuilt/x"], &["copy"]),
            (&["cabin.toml"], &[]),
            (&["Cabin.TOML"], &[]),
        ];
        for (patches, with_copy) in cases {
            let copies = if with_copy.is_empty() {
                Vec::new()
            } else {
                vec![copy().unwrap()]
            };
            let err = UpstreamProvenance::new(
                URL,
                CHECKSUM,
                "tar.gz",
                None,
                copies,
                patches.iter().map(|p| (*p).to_owned()).collect(),
            )
            .unwrap_err();
            assert_matches!(
                err,
                UpstreamError::ConflictingPatchPath { .. },
                "{patches:?}: {err:?}"
            );
        }
        // Distinct, non-aliasing paths coexist with a copy plan.
        UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            None,
            vec![copy().unwrap()],
            vec!["patches/0001-fix.patch".into()],
        )
        .unwrap();
    }

    fn with_empty_files(
        copies: Vec<UpstreamCopy>,
        patches: &[&str],
        empty_files: &[&str],
    ) -> Result<UpstreamProvenance, UpstreamError> {
        UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            None,
            copies,
            patches.iter().map(|p| (*p).to_owned()).collect(),
        )?
        .with_empty_files(empty_files.iter().map(|p| (*p).to_owned()).collect())
    }

    #[test]
    fn accepts_empty_files_in_declaration_order() {
        let upstream =
            with_empty_files(Vec::new(), &[], &["cabin/config.h", "foo_export.h"]).unwrap();
        assert_eq!(
            upstream.empty_files(),
            [
                Utf8PathBuf::from("cabin/config.h"),
                Utf8PathBuf::from("foo_export.h"),
            ]
        );
        assert!(valid().empty_files().is_empty());
    }

    #[test]
    fn rejects_unsafe_empty_file_paths() {
        for path in [
            "",
            "../escape.h",
            "/abs.h",
            "./config.h",
            "cabin//config.h",
            "cabin\\config.h",
            "config.h.",
            "con",
            &"a".repeat(256),
            &format!("{}/{}", "d".repeat(200), "f".repeat(60)),
        ] {
            let err = with_empty_files(Vec::new(), &[], &[path]).unwrap_err();
            assert_matches!(
                err,
                UpstreamError::UnsafeEmptyFilePath { .. },
                "{path:?}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_too_many_empty_files() {
        let paths: Vec<String> = (0..=MAX_EMPTY_FILES).map(|i| format!("{i}.h")).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let err = with_empty_files(Vec::new(), &[], &paths).unwrap_err();
        assert_matches!(err, UpstreamError::TooManyEmptyFiles { count } if count == MAX_EMPTY_FILES + 1);
        with_empty_files(Vec::new(), &[], &paths[..MAX_EMPTY_FILES]).unwrap();
    }

    #[test]
    fn rejects_conflicting_empty_file_paths() {
        // Each empty file is a new path of the tree, so a duplicate, a
        // fold collision or a nesting with another entry, a copy path
        // (`from` and `to`), a patch file, or the root manifest can
        // never materialize.
        let copy = || {
            vec![UpstreamCopy::new("scripts/config.h.prebuilt".into(), "config.h".into()).unwrap()]
        };
        let patches = &["patches/0001-fix.patch"][..];
        let cases: &[&[&str]] = &[
            &["cabin/config.h", "cabin/config.h"],
            &["cabin/config.h", "Cabin/Config.H"],
            &["cabin/\u{e9}.h", "cabin/e\u{301}.h"],
            &["cabin", "cabin/config.h"],
            &["config.h"],
            &["CONFIG.h"],
            &["config.h/x.h"],
            &["scripts"],
            &["scripts/config.h.prebuilt"],
            &["patches/0001-fix.patch"],
            &["Patches/0001-FIX.patch"],
            &["patches"],
            &["patches/0001-fix.patch/x.h"],
            &["cabin.toml"],
            &["Cabin.TOML"],
            &["cabin.toml/x.h"],
        ];
        for empty_files in cases {
            let err = with_empty_files(copy(), patches, empty_files).unwrap_err();
            assert_matches!(
                err,
                UpstreamError::ConflictingEmptyFilePath { .. },
                "{empty_files:?}: {err:?}"
            );
        }
        // Distinct, non-aliasing paths coexist with copies and patches.
        with_empty_files(copy(), patches, &["cabin/config.h", "include/foo_export.h"]).unwrap();
    }

    #[test]
    fn empty_files_serialize_between_patches_and_copy_and_round_trip() {
        let upstream = with_empty_files(
            vec![UpstreamCopy::new("a".into(), "b".into()).unwrap()],
            &["patches/0001-fix.patch"],
            &["cabin/config.h"],
        )
        .unwrap();
        // The only TOML layout the manifest accepts puts every plain
        // key before the `[[copy]]` array-of-tables.
        let json = serde_json::to_string(&upstream).unwrap();
        assert_eq!(
            json,
            format!(
                r#"{{"url":"{URL}","checksum":"{CHECKSUM}","format":"tar.gz","patches":["patches/0001-fix.patch"],"empty-files":["cabin/config.h"],"copy":[{{"from":"a","to":"b"}}]}}"#
            )
        );
        let back: UpstreamProvenance = serde_json::from_str(&json).unwrap();
        assert_eq!(back, upstream);

        // Validation runs on deserialization too.
        let bad = json.replace("cabin/config.h", "../config.h");
        assert!(serde_json::from_str::<UpstreamProvenance>(&bad).is_err());
        let bad = json.replace("cabin/config.h", "b");
        assert!(serde_json::from_str::<UpstreamProvenance>(&bad).is_err());
    }

    #[test]
    fn serializes_in_manifest_key_spelling_and_omits_absent_fields() {
        let full = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            Some("library-1.2.3".into()),
            vec![UpstreamCopy::new("scripts/config.h.prebuilt".into(), "config.h".into()).unwrap()],
            Vec::new(),
        )
        .unwrap();
        let value = serde_json::to_value(&full).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "url": URL,
                "checksum": CHECKSUM,
                "format": "tar.gz",
                "strip-prefix": "library-1.2.3",
                "copy": [{"from": "scripts/config.h.prebuilt", "to": "config.h"}],
            })
        );

        let minimal =
            UpstreamProvenance::new(URL, CHECKSUM, "zip", None, Vec::new(), Vec::new()).unwrap();
        let value = serde_json::to_value(&minimal).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"url": URL, "checksum": CHECKSUM, "format": "zip"})
        );

        // `patches` renders between `strip-prefix` and `copy`,
        // matching the only TOML layout the manifest accepts (a plain
        // key cannot follow the `[[copy]]` array-of-tables).
        let patched = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            None,
            vec![UpstreamCopy::new("a".into(), "b".into()).unwrap()],
            vec!["patches/0001-fix.patch".into()],
        )
        .unwrap();
        let value = serde_json::to_value(&patched).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "url": URL,
                "checksum": CHECKSUM,
                "format": "tar.gz",
                "patches": ["patches/0001-fix.patch"],
                "copy": [{"from": "a", "to": "b"}],
            })
        );
    }

    #[test]
    fn patch_declarations_round_trip_through_json() {
        let full = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            Some("library-1.2.3".into()),
            Vec::new(),
            vec!["patches/0001-fix.patch".into()],
        )
        .unwrap();
        let json = serde_json::to_string(&full).unwrap();
        let back: UpstreamProvenance = serde_json::from_str(&json).unwrap();
        assert_eq!(back, full);

        // Validation runs on deserialization: a stored document with
        // an escaping patch path never produces a value.
        let bad = json.replace("patches/0001-fix.patch", "../escape.patch");
        assert!(serde_json::from_str::<UpstreamProvenance>(&bad).is_err());
    }

    #[test]
    fn deserialization_round_trips_and_validates() {
        let full = UpstreamProvenance::new(
            URL,
            CHECKSUM,
            "tar.gz",
            Some("library-1.2.3".into()),
            vec![UpstreamCopy::new("a".into(), "b".into()).unwrap()],
            Vec::new(),
        )
        .unwrap();
        let json = serde_json::to_string(&full).unwrap();
        let back: UpstreamProvenance = serde_json::from_str(&json).unwrap();
        assert_eq!(back, full);

        // Validation runs on deserialization too: a stored document
        // with a non-HTTPS URL or an escaping copy path never
        // produces a value.
        let bad_url = json.replace("https://", "http://");
        assert!(serde_json::from_str::<UpstreamProvenance>(&bad_url).is_err());
        let bad_copy = json.replace("\"from\":\"a\"", "\"from\":\"../a\"");
        assert!(serde_json::from_str::<UpstreamProvenance>(&bad_copy).is_err());
    }

    fn fill_of(entries: &[(&str, FillValue)]) -> BTreeMap<String, FillValue> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    #[test]
    fn fill_tables_are_validated() {
        let copy = || UpstreamCopy::new("config.h.in".into(), "config.h".into()).unwrap();
        let on = FillValue::Bool(true);
        let long_key = "K".repeat(MAX_FILL_KEY_BYTES + 1);
        for key in ["", "1A", "A-B", "A B", "A.B", "\u{e9}", long_key.as_str()] {
            let err = copy().with_fill(fill_of(&[(key, on.clone())])).unwrap_err();
            assert_matches!(err, UpstreamError::InvalidFillKey { .. }, "{key:?}");
        }
        for value in ["v".repeat(MAX_FILL_VALUE_BYTES + 1), "a\0b".to_owned()] {
            let err = copy()
                .with_fill(fill_of(&[("A", FillValue::String(value))]))
                .unwrap_err();
            assert_matches!(err, UpstreamError::InvalidFillValue { .. });
        }
        let err = copy().with_fill(BTreeMap::new()).unwrap_err();
        assert_matches!(err, UpstreamError::EmptyFill { .. });
        let too_many: BTreeMap<_, _> = (0..=MAX_FILL_KEYS)
            .map(|i| (format!("K{i}"), on.clone()))
            .collect();
        let err = copy().with_fill(too_many).unwrap_err();
        assert_matches!(err, UpstreamError::TooManyFillKeys { count: 65 });

        // The caps themselves are accepted.
        let at_caps: BTreeMap<_, _> = (0..MAX_FILL_KEYS)
            .map(|i| {
                let key = format!("_{i:0>63}");
                (key, FillValue::String("v".repeat(MAX_FILL_VALUE_BYTES)))
            })
            .collect();
        assert_eq!(copy().with_fill(at_caps).unwrap().fill().len(), 64);
    }

    #[test]
    fn fill_serializes_sorted_and_round_trips() {
        let copy = UpstreamCopy::new("v.h.in".into(), "v.h".into())
            .unwrap()
            .with_fill(fill_of(&[
                ("ZED", FillValue::Bool(false)),
                ("A_1", FillValue::String("0.31".into())),
            ]))
            .unwrap();
        let declared =
            UpstreamProvenance::new(URL, CHECKSUM, "zip", None, vec![copy], Vec::new()).unwrap();
        let json = serde_json::to_string(&declared).unwrap();
        assert!(
            json.ends_with(
                r#""copy":[{"from":"v.h.in","to":"v.h","fill":{"A_1":"0.31","ZED":false}}]}"#
            ),
            "{json}"
        );
        let back: UpstreamProvenance = serde_json::from_str(&json).unwrap();
        assert_eq!(back, declared);

        // Stored documents are validated like manifests: an empty
        // table, a value of another type, and a bad key never load.
        for bad in [
            r#""fill":{}"#,
            r#""fill":{"A_1":1}"#,
            r#""fill":{"1A":true}"#,
        ] {
            let json = json.replace(r#""fill":{"A_1":"0.31","ZED":false}"#, bad);
            assert!(
                serde_json::from_str::<UpstreamProvenance>(&json).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn deserialization_rejects_unknown_fields() {
        let err = serde_json::from_value::<UpstreamProvenance>(serde_json::json!({
            "url": URL, "checksum": CHECKSUM, "format": "zip", "mirror": "https://x.example"
        }))
        .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");

        // The retired `sha256` key is a plain unknown field.
        let err = serde_json::from_value::<UpstreamProvenance>(serde_json::json!({
            "url": URL, "checksum": CHECKSUM, "format": "zip", "sha256": SHA
        }))
        .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }
}
