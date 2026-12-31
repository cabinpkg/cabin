use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cabin_fs::path::PortabilityViolation;
use camino::Utf8PathBuf;

use serde::{Deserialize, Serialize};
#[cfg(verus_only)]
use vstd::laws_cmp::obeys_cmp;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::btree::btree_set_inv;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::build_flags::ProfileSettings;
use crate::compiler_wrapper::CompilerWrapperRequest;
use crate::condition::{Condition, ConditionContext, TargetPlatform};
use crate::config::Features;
use crate::error::ValidationError;
use crate::language_standard::LanguageStandardSettings;
use crate::patch::PatchManifestSettings;
use crate::profile::{ProfileDefinition, ProfileName};
use crate::toolchain::ToolchainSettings;

/// Validated package name: either a bare `name` or a scoped
/// `<scope>/<name>`.
///
/// Bare names exist only in local manifests (path dependencies,
/// unpublished packages); registry packages are always scoped, and
/// the publish flow rejects bare names.  There is no alias or short
/// name mechanism: the full string is the one canonical identity
/// everywhere (manifest, index, lockfile, resolver), so `as_str` /
/// `Display` always yield it verbatim.
///
/// A scoped name contains exactly one `/`.  The scope must satisfy
/// [`is_valid_package_scope`]; the package part (and a bare name)
/// must satisfy [`is_valid_package_base_name`].  Both grammars are
/// lowercase-only and every comparison is byte-exact: `Foo` is
/// rejected, never folded to `foo`.  Because `/` is a path
/// separator, the full string must never be used as a single
/// filesystem path component - path sinks go through
/// [`PackageName::path_components`] instead of `as_str`.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(remote = "PackageName", try_from = "String", into = "String")]
#[verus_verify]
pub struct PackageName(String);

crate::impl_serde!(Serialize, Deserialize for PackageName);

impl PackageName {
    /// Construct a [`PackageName`] after running validation rules.
    ///
    /// See [`is_valid_package_base_name`] (bare names and the package
    /// part) and [`is_valid_package_scope`] (the scope part) for the
    /// full predicates.
    ///
    /// # Errors
    /// Returns [`ValidationError::EmptyPackageName`] for an empty name,
    /// [`ValidationError::PackageNameContainsWhitespace`] when the name
    /// contains whitespace,
    /// [`ValidationError::PackageNameTooManySlashes`] when the name
    /// contains more than one `/`,
    /// [`ValidationError::InvalidPackageScope`] when the scope part fails
    /// [`is_valid_package_scope`], and
    /// [`ValidationError::InvalidPackageName`] when a bare name or the
    /// package part fails [`is_valid_package_base_name`].
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ValidationError::EmptyPackageName);
        }
        if value.chars().any(char::is_whitespace) {
            return Err(ValidationError::PackageNameContainsWhitespace(value));
        }
        let (Some(scope), base) = split_at_slash(&value) else {
            if !is_valid_package_base_name(&value) {
                return Err(ValidationError::InvalidPackageName(value));
            }
            return Self::with_portable_components(value);
        };
        if base.contains('/') {
            return Err(ValidationError::PackageNameTooManySlashes(value));
        }
        if !is_valid_package_scope(scope) {
            return Err(ValidationError::InvalidPackageScope { name: value });
        }
        if !is_valid_package_base_name(base) {
            return Err(ValidationError::InvalidPackageName(value));
        }
        Self::with_portable_components(value)
    }

    /// Each part of a name is a directory under a build's `packages/`,
    /// so none may be a Windows device name.  The grammar leaves that
    /// the only way a part fails to be portable.  The registry refuses
    /// the same names (`api/src/names.rs`).
    fn with_portable_components(value: String) -> Result<Self, ValidationError> {
        match value
            .split('/')
            .find(|part| cabin_fs::path::component_portability(part).is_some())
        {
            Some(device) => Err(ValidationError::WindowsDevicePackageName {
                device: device.to_owned(),
                name: value,
            }),
            None => Ok(Self(value)),
        }
    }
}

verus! {

// A targeted lockfile update must reach the solver with exactly the
// requested name. The derived clone lacks this postcondition.
impl Clone for PackageName {
    fn clone(&self) -> (copy: Self)
        ensures copy == *self,
    {
        Self(self.0.clone())
    }
}

/// Split the original UTF-8 spelling at its first slash.
fn split_at_slash(name: &str) -> (parts: (Option<&str>, &str))
    ensures
        match name.spec_bytes().index_of_first(b'/') {
            Some(i) => parts.0 matches Some(scope)
                && scope.spec_bytes() == name.spec_bytes().take(i)
                && parts.1.spec_bytes() == name.spec_bytes().skip(i + 1),
            None => parts.0 is None && parts.1 == name,
        },
{
    let bytes = name.as_bytes();
    for (i, byte) in iter: bytes.iter().enumerate()
        invariant
            bytes@ == name.spec_bytes(),
            forall|j: int| 0 <= j < iter.index() ==> #[trigger] bytes@[j] != b'/',
    {
        if *byte == b'/' {
            proof {
                bytes@.index_of_first_ensures(b'/');
                assert(bytes@.contains(b'/'));
                vstd::utf8::encode_utf8_valid_utf8(name@);
                vstd::utf8::is_char_boundary_iff_is_leading_byte(bytes@, i as int);
            }
            let (scope, rest) = name.split_at(i);
            proof {
                vstd::utf8::encode_utf8_valid_utf8(rest@);
                reveal_with_fuel(vstd::utf8::is_char_boundary, 2);
            }
            let base = rest.split_at(1).1;
            proof {
                assert(base.spec_bytes() =~= bytes@.skip(i + 1));
            }
            return (Some(scope), base);
        }
    }
    proof {
        bytes@.index_of_first_ensures(b'/');
    }
    (None, name)
}

/// Where to look for a header unit. A system header is a name the
/// compiler resolves, never an absolute path saved in the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderRoot {
    Package,
    Generated,
    System,
}

/// Only a literal first component with a following slash selects
/// the script output directory or the compiler's angle-bracket search.
pub fn header_path(path: &str) -> (parts: (HeaderRoot, &str))
    ensures
        match path.spec_bytes().index_of_first(b'/') {
            Some(i) => if path.spec_bytes().take(i) == "@out".spec_bytes() {
                parts.0 is Generated && parts.1.spec_bytes() == path.spec_bytes().skip(i + 1)
            } else if path.spec_bytes().take(i) == "@system".spec_bytes() {
                parts.0 is System && parts.1.spec_bytes() == path.spec_bytes().skip(i + 1)
            } else {
                parts == (HeaderRoot::Package, path)
            },
            None => parts == (HeaderRoot::Package, path),
        },
{
    let (dir, file) = split_at_slash(path);
    match dir {
        Some(dir) if dir.as_bytes() == "@out".as_bytes() => {
            proof { assert(dir.spec_bytes() =~= "@out".spec_bytes()); }
            (HeaderRoot::Generated, file)
        },
        Some(dir) if dir.as_bytes() == "@system".as_bytes() => {
            proof { assert(dir.spec_bytes() =~= "@system".spec_bytes()); }
            (HeaderRoot::System, file)
        },
        _ => (HeaderRoot::Package, path),
    }
}

/// All names must pass the shared archive path check. A system name
/// also reaches the driver as a bare argument, so exclude response
/// files, switches and the standard-input marker.
fn header_argument(root: HeaderRoot, name: &str, safe_path: bool) -> (valid: bool)
    ensures
        valid == (safe_path && (!(root is System) || (name.spec_bytes().len() > 0 &&
            name.spec_bytes()[0] != b'@' && name.spec_bytes()[0] != b'-'))),
{
    let bytes = name.as_bytes();
    safe_path && (!matches!(root, HeaderRoot::System) ||
        (!bytes.is_empty() && bytes[0] != b'@' && bytes[0] != b'-'))
}

/// Packaging and clean use the original spelling of every package file.
fn package_header(path: &str) -> (file: Option<&str>)
    ensures
        file == match path.spec_bytes().index_of_first(b'/') {
            Some(i) if path.spec_bytes().take(i) == "@out".spec_bytes()
                || path.spec_bytes().take(i) == "@system".spec_bytes() => None,
            _ => Some(path),
        },
{
    match header_path(path).0 {
        HeaderRoot::Package => Some(path),
        HeaderRoot::Generated | HeaderRoot::System => None,
    }
}

impl PackageName {
    pub closed spec fn spelling(&self) -> Seq<char> {
        self.0@
    }

    pub fn as_str(&self) -> (name: &str)
        ensures name@ == self.spelling(),
    {
        self.0.as_str()
    }

    /// Membership by full spelling, assuming lawful string ordering
    /// and the standard library's tree invariant.
    pub fn is_in(&self, names: &BTreeSet<String>) -> (found: bool)
        ensures
            obeys_cmp::<String>() && btree_set_inv(names)
                ==> found == names.deep_view().contains(self.spelling()),
    {
        broadcast use vstd::std_specs::btree::lemma_btree_set_contains_ensures_if_obeys_cmp_deep_eq;
        proof {
            reveal(vstd::laws_cmp::obeys_cmp_ord);
            reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
            assert(obeys_cmp::<String>() ==> vstd::laws_cmp::obeys_cmp_deep_eq::<String>());
        }
        names.contains(&self.0)
    }

    /// The scope part of a scoped name, `None` for a bare name.
    pub fn scope(&self) -> (scope: Option<&str>)
        ensures
            match vstd::utf8::encode_utf8(self.spelling()).index_of_first(b'/') {
                Some(i) => scope matches Some(s)
                    && s.spec_bytes() == vstd::utf8::encode_utf8(self.spelling()).take(i),
                None => scope is None,
            },
    {
        split_at_slash(self.as_str()).0
    }

    /// The part after the slash, or the whole bare name.
    pub fn base_name(&self) -> (base: &str)
        ensures
            match vstd::utf8::encode_utf8(self.spelling()).index_of_first(b'/') {
                Some(i) => base.spec_bytes() == vstd::utf8::encode_utf8(self.spelling()).skip(i + 1),
                None => base@ == self.spelling(),
            },
    {
        split_at_slash(self.as_str()).1
    }

    pub fn is_scoped(&self) -> (scoped: bool)
        ensures scoped == vstd::utf8::encode_utf8(self.spelling()).contains(b'/'),
    {
        proof {
            vstd::utf8::encode_utf8(self.spelling()).index_of_first_ensures(b'/');
        }
        self.scope().is_some()
    }

    /// Whether the `[package.upstream]` rule lets this package be
    /// published: only the `cabin-ports` scope, matched whole, may
    /// declare the table, and no scope has to.
    pub fn upstream_permitted(&self, declared: bool) -> (permitted: bool)
        ensures
            permitted == (declared ==> {
                let bytes = vstd::utf8::encode_utf8(self.spelling());
                bytes.index_of_first(b'/') matches Some(i)
                    && vstd::utf8::decode_utf8(bytes.take(i)) == "cabin-ports"@
            }),
    {
        if !declared {
            return true;
        }
        match self.scope() {
            Some(scope) => {
                proof {
                    vstd::utf8::encode_utf8_decode_utf8(scope@);
                }
                scope == "cabin-ports"
            },
            None => false,
        }
    }
}

} // verus!

impl PackageName {
    /// Filesystem path components for this package's directory
    /// subtree: `[scope, name]` for a scoped name, `[name]` for a
    /// bare one.  Every name-to-path sink must fold these into the
    /// base directory instead of joining `as_str`, which would embed
    /// a `/` into what callers treat as one component.  Each yielded
    /// component satisfies [`is_path_safe_name`] by construction: the
    /// scope and package-part grammars are both strict subsets of it.
    pub fn path_components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Filename fragment identifying this package inside artifact and
    /// staging filenames (`<stem>-<version>.zip` /
    /// `<stem>-<version>.json`): `<scope>-<name>` for a scoped name,
    /// the bare name otherwise.  The scope is embedded on purpose so a
    /// downloaded archive stays self-identifying outside the registry
    /// directory tree.
    pub fn artifact_stem(&self) -> String {
        self.0.replace('/', "-")
    }
}

verus! {

pub open spec fn path_safe_name(bytes: Seq<u8>) -> bool {
    &&& bytes.len() > 0
    &&& forall|i: int| 0 <= i < bytes.len() ==> {
        ||| package_alphanumeric(#[trigger] bytes[i])
        ||| b'A' <= bytes[i] <= b'Z'
        ||| bytes[i] == b'_'
        ||| i > 0 && (bytes[i] == b'-' || bytes[i] == b'.')
    }
}

/// Single-component path-safety predicate.
///
/// A name passes when it is safe to use, all at once, as
/// (a) a single filesystem path component on every supported
/// host OS (no separator, not `.` or `..`), (b) a single
/// sparse-HTTP URL path segment, and (c) a fragment of an artifact
/// filename.  It guards [`TargetName`], pkg-config module names (such
/// as `glib-2.0` or `SDL2`), and the
/// sparse-HTTP index client, which re-vets each `/`-separated part
/// of a package name.  Package names themselves use the stricter
/// [`is_valid_package_base_name`] and [`is_valid_package_scope`]
/// grammars, both subsets of this one.
///
/// A name is valid iff:
///
/// - it is non-empty;
/// - it consists only of ASCII letters (`A-Z`, `a-z`), ASCII
///   digits (`0-9`), `_`, `-`, and `.`;
/// - it is not equal to `.` or `..`;
/// - it does not start with `.` or `-`.
///
/// Consequences:
///
/// - `foo..bar` is accepted: it is not a parent reference
///   because the name is not equal to `..` and does not start
///   with a dot.  Path resolvers do not interpret the embedded
///   `..` substring as a navigation.
/// - A leading `-` is rejected so the name cannot be mistaken
///   for a flag when it reaches an argv-driven tool (e.g.,
///   `pkg-config`, the linker), or for the start of a CLI
///   short-option block.  An embedded `-` (like `foo-bar`) is
///   still fine.
/// - URL-reserved characters (`?`, `#`, `%`, `:`), Windows-
///   reserved filename characters (`< > : " | ? *`), path
///   separators (`/`, `\`), control characters, and non-ASCII
///   characters are all outside the allowed alphabet.
/// - A trailing `.` and a Windows device stem (`CON`, `NUL`, ...)
///   pass; [`TargetName::new`] rejects them separately through
///   [`cabin_fs::path::component_portability`].
pub fn is_path_safe_name(name: &str) -> (valid: bool)
    ensures
        valid == path_safe_name(name.spec_bytes()),
{
    let bytes = name.as_bytes();
    if bytes.is_empty() || matches!(bytes[0], b'.' | b'-') {
        return false;
    }
    for &b in chars: bytes
        invariant
            bytes@ == name.spec_bytes(),
            forall|i: int| 0 <= i < chars.index() ==>
                package_alphanumeric(#[trigger] bytes@[i]) || b'A' <= bytes@[i] <= b'Z'
                    || bytes@[i] == b'_' || bytes@[i] == b'-' || bytes@[i] == b'.',
    {
        if !matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.') {
            return false;
        }
    }
    true
}

pub open spec fn package_alphanumeric(b: u8) -> bool {
    b'a' <= b <= b'z' || b'0' <= b <= b'9'
}

/// Scope validity predicate for scoped package names.
///
/// Mirrors the registry's scope grammar (`api/src/routes.rs`,
/// `is_valid_scope`): `[a-z0-9]([a-z0-9-]*[a-z0-9])?`, at most 39
/// bytes.  The grammar is GitHub-login-compatible on purpose: a scope
/// is granted by proving control of the same-named GitHub account
/// (logins are lowercased at claim time), so every claimable login
/// must fit.
pub fn is_valid_package_scope(scope: &str) -> (valid: bool)
    ensures
        valid ==> path_safe_name(scope.spec_bytes()),
        valid == {
            let s = scope.spec_bytes();
            &&& 1 <= s.len() <= 39
            &&& forall|i: int| 0 <= i < s.len() ==> package_alphanumeric(#[trigger] s[i])
                || (s[i] == b'-' && 0 < i < s.len() - 1)
        },
{
    let bytes = scope.as_bytes();
    if bytes.is_empty() || bytes.len() > 39 || bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    for &b in chars: bytes
        invariant
            bytes@ == scope.spec_bytes(),
            forall|i: int| 0 <= i < chars.index() ==> package_alphanumeric(#[trigger] bytes@[i])
                || bytes@[i] == b'-',
    {
        if !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-') {
            return false;
        }
    }
    true
}

/// Grammar for a bare package name and the package part of a scoped
/// one: `^[a-z0-9][a-z0-9_-]*$`.  Every package identity - manifests,
/// dependency keys, lockfiles, indexes, both registry kinds - goes
/// through [`PackageName`], which enforces it; the hosted registry
/// mirrors it (`api/src/routes.rs`, `is_valid_name`).
pub fn is_valid_package_base_name(name: &str) -> (valid: bool)
    ensures
        valid ==> path_safe_name(name.spec_bytes()),
        valid == {
            let s = name.spec_bytes();
            &&& s.len() > 0
            &&& forall|i: int| 0 <= i < s.len() ==> package_alphanumeric(#[trigger] s[i])
                || (i > 0 && (s[i] == b'_' || s[i] == b'-'))
        },
{
    let bytes = name.as_bytes();
    if bytes.is_empty() || matches!(bytes[0], b'_' | b'-') {
        return false;
    }
    for &b in chars: bytes
        invariant
            bytes@ == name.spec_bytes(),
            forall|i: int| 0 <= i < chars.index() ==> package_alphanumeric(#[trigger] bytes@[i])
                || bytes@[i] == b'_' || bytes@[i] == b'-',
    {
        if !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-') {
            return false;
        }
    }
    true
}

} // verus!

fn validate_path_safe_name(
    value: String,
    empty: ValidationError,
    whitespace: impl FnOnce(String) -> ValidationError,
    unsafe_name: impl FnOnce(String) -> ValidationError,
) -> Result<String, ValidationError> {
    if value.is_empty() {
        return Err(empty);
    }
    if value.chars().any(char::is_whitespace) {
        return Err(whitespace(value));
    }
    if !is_path_safe_name(&value) {
        return Err(unsafe_name(value));
    }
    Ok(value)
}

/// Whether `raw` is a valid `interface-defines` entry: `NAME` or
/// `NAME=value` with a C identifier for `NAME` and no control or
/// bidirectional-formatting characters anywhere, since a failed build
/// echoes the command line.  The value is otherwise free: it reaches
/// the compiler as one quoted argument.
pub fn is_valid_interface_define(raw: &str) -> bool {
    let name = raw.split_once('=').map_or(raw, |(name, _)| name);
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && crate::escape_control_chars(raw) == raw
}

/// Grammar for a `links` native-library identity: non-empty ASCII
/// letters, digits, `.`, `_`, `+`, and `-`.  Deliberately not the
/// path-safe target-name grammar - a `links` value never becomes a
/// filesystem path component, and real identities need `+`
/// (`stdc++`-style names) that artifact stems reject.  The hosted
/// registry mirrors this rule lexically in its publish validation.
///
/// # Errors
/// Returns [`ValidationError::InvalidLinksValue`] echoing the
/// offending value.
pub fn validate_links_identity(value: &str) -> Result<(), ValidationError> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        return Err(ValidationError::InvalidLinksValue(value.to_owned()));
    }
    Ok(())
}

verus! {

/// Why a `header-units` key cannot import headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImporterFault {
    Unknown,
    /// Clang refuses to load two compiled forms of one header. A compiled
    /// interface records the one it read, which its importers would load
    /// beside their own or another interface's.
    Interface,
    /// Clang cannot import a header after reading its text, which is what
    /// a check and the compilation database do with a precompiled header.
    Prefixed,
}

/// The source list includes conditional sources on every platform.
/// Header-to-header edges use the same keys as the source-to-header edges.
/// `interface` and `prefixed` describe `key` as a source.
fn importer_fault(
    kind: TargetKind,
    key: &str,
    interface: bool,
    prefixed: bool,
    sources: &[(&str, Option<crate::SourceLanguage>)],
    headers: &[&str],
) -> (fault: Option<ImporterFault>)
    ensures
        fault == if kind is HeaderOnly {
            Some(ImporterFault::Unknown)
        } else if exists|i: int| 0 <= i < sources@.len() && #[trigger] sources@[i].0@ == key@
            && sources@[i].1 == Some(crate::SourceLanguage::Cxx) {
            if interface {
                Some(ImporterFault::Interface)
            } else if prefixed {
                Some(ImporterFault::Prefixed)
            } else {
                None
            }
        } else if exists|i: int| 0 <= i < headers@.len() && #[trigger] headers@[i]@ == key@ {
            None
        } else {
            Some(ImporterFault::Unknown)
        },
{
    if kind.is_header_only() {
        return Some(ImporterFault::Unknown);
    }
    for (source, language) in row: sources
        invariant
            !(kind is HeaderOnly),
            forall|i: int| 0 <= i < row.index() ==>
                #[trigger] sources@[i].0@ != key@ ||
                    sources@[i].1 != Some(crate::SourceLanguage::Cxx),
    {
        if *source == key && matches!(language, Some(crate::SourceLanguage::Cxx)) {
            assert(sources@[row.index() as int].0@ == key@);
            return if interface {
                Some(ImporterFault::Interface)
            } else if prefixed {
                Some(ImporterFault::Prefixed)
            } else {
                None
            };
        }
    }
    if headers.contains(&key) {
        None
    } else {
        Some(ImporterFault::Unknown)
    }
}

} // verus!

fn validate_header_units(target: &Target) -> Result<(), ValidationError> {
    if target.header_units.is_empty() {
        return Ok(());
    }
    let sources: HashMap<_, _> = target
        .declared_sources()
        .filter(|path| !crate::is_objective_cxx(path))
        .map(|path| (path.as_str(), crate::classify_source(path)))
        .collect();
    let headers: Vec<_> = target
        .header_units
        .values()
        .flatten()
        .map(String::as_str)
        .collect();
    for path in &headers {
        let (root, name) = header_path(path);
        if !header_argument(root, name, crate::upstream::is_safe_archive_path(name)) {
            return Err(ValidationError::InvalidHeaderUnitPath {
                target: target.name.as_str().to_owned(),
                path: (*path).to_owned(),
            });
        }
    }
    let declared: HashSet<_> = headers.iter().copied().collect();
    for key in target.header_units.keys() {
        let path = camino::Utf8Path::new(key);
        let interface = crate::is_module_source(path);
        let prefixed = target.pch.cxx.is_some() && !target.pch.exclude.contains(path);
        // Only the entries equal to `key` decide.
        let source = sources
            .get_key_value(key.as_str())
            .map(|(path, language)| (*path, *language));
        let header = declared.get(key.as_str()).copied();
        if let Some(fault) = importer_fault(
            target.kind,
            key,
            interface,
            prefixed,
            source.as_slice(),
            header.as_slice(),
        ) {
            let (target, path) = (target.name.as_str().to_owned(), key.clone());
            return Err(match fault {
                ImporterFault::Unknown => {
                    ValidationError::UnknownHeaderUnitImporter { target, path }
                }
                ImporterFault::Interface => {
                    ValidationError::HeaderUnitsInModuleInterface { target, path }
                }
                ImporterFault::Prefixed => {
                    ValidationError::HeaderUnitsAfterPrecompiledHeader { target, path }
                }
            });
        }
    }
    Ok(())
}

/// A target's `include-dirs` are joined onto the manifest directory and
/// handed to the compiler as `-I` / `-isystem`, and a dependency's land
/// on its *consumers'* command lines.  An entry that escapes the package
/// root would therefore let a package point the include search at a
/// directory it does not ship - a registry dependency could aim it at
/// the consumer's home directory and read files back out through
/// `#include`.  Same rule the `[profile]` layer's include dirs already
/// follow, and the one the planner already applies to `sources`.
fn validate_target_include_dirs(target: &Target) -> Result<(), ValidationError> {
    for dir in &target.include_dirs {
        let Some(escape) = crate::build_flags::include_dir_escape(dir) else {
            continue;
        };
        let (target, path) = (target.name.as_str().to_owned(), dir.as_str().to_owned());
        return Err(match escape {
            crate::build_flags::IncludeDirEscape::Absolute => {
                ValidationError::TargetIncludeDirIsAbsolute { target, path }
            }
            crate::build_flags::IncludeDirEscape::Parent => {
                ValidationError::TargetIncludeDirHasParent { target, path }
            }
        });
    }
    Ok(())
}

impl AsRef<str> for PackageName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PackageName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for PackageName {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        PackageName::new(value)
    }
}

impl From<PackageName> for String {
    fn from(value: PackageName) -> Self {
        value.0
    }
}

/// Validated target name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(remote = "TargetName", try_from = "String", into = "String")]
#[verus_verify]
pub struct TargetName(String);

crate::impl_serde!(Serialize, Deserialize for TargetName);

impl TargetName {
    /// Construct a [`TargetName`] after running validation.
    ///
    /// Target names are joined into filesystem paths by the build
    /// planner (object directories, executable and library paths):
    /// a name like `[target."../escape"]` would
    /// otherwise let a malicious manifest write artifacts outside
    /// the selected `--build-dir`.  The grammar is enforced through
    /// [`is_path_safe_name`], which already covers path separators,
    /// `..` / `.`, leading `.` or `-`, control characters, non-ASCII
    /// bytes, and Windows-reserved filename characters in a single
    /// rule.  A target name is a build-graph identity, not a package
    /// identity, so it keeps this looser grammar.
    ///
    /// # Errors
    /// Returns [`ValidationError::EmptyTargetName`] for an empty name,
    /// [`ValidationError::TargetNameContainsWhitespace`] when the name contains
    /// whitespace, [`ValidationError::UnsafeTargetName`] when it fails the
    /// [`is_path_safe_name`] predicate, and
    /// [`ValidationError::NonPortableTargetName`] when Windows would read
    /// it as another name or a device
    /// ([`cabin_fs::path::component_portability`]).
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let name = validate_path_safe_name(
            value.into(),
            ValidationError::EmptyTargetName,
            ValidationError::TargetNameContainsWhitespace,
            ValidationError::UnsafeTargetName,
        )?;
        let reason = match cabin_fs::path::component_portability(&name) {
            None => return Ok(Self(name)),
            Some(PortabilityViolation::TrailingDot) => {
                "target names must not end with `.`, which Windows drops from file names, so the target's outputs could take another target's paths"
            }
            Some(PortabilityViolation::WindowsDeviceName) => {
                "the part of a target name before its first `.` must not be a Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, or `LPT1`-`LPT9`, in any letter case), which Windows cannot use as a file or directory name"
            }
            // Of the rest, `is_path_safe_name` leaves the name rules.
            Some(other) => other.detail(),
        };
        Err(ValidationError::NonPortableTargetName { name, reason })
    }
}

verus! {

impl TargetName {
    pub closed spec fn spelling(&self) -> Seq<char> {
        self.0@
    }

    pub fn as_str(&self) -> (name: &str)
        ensures name@ == self.spelling(),
    {
        self.0.as_str()
    }
}

} // verus!

impl AsRef<str> for TargetName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TargetName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for TargetName {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        TargetName::new(value)
    }
}

impl From<TargetName> for String {
    fn from(value: TargetName) -> Self {
        value.0
    }
}

/// What kind of artifact a target produces.
///
/// Target kinds describe artifact role only.  Source-language
/// classification is per-file, based on source extension: `.c`
/// compiles as C, `.cc` / `.cpp` / `.cxx` / `.c++` / `.C` compile
/// as C++.  A single target may freely mix C/C++ sources; the
/// planner selects the compiler per source and selects the link
/// driver from the direct and transitive source-language closure
/// (C++ if any object is C++, otherwise C).
///
/// The string representations are stable: they are written by the manifest
/// parser, surfaced by `cabin metadata`, and consumed by the build graph
/// planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(remote = "TargetKind")]
#[verus_verify]
pub enum TargetKind {
    /// Static-archive library (`lib<name>.a`, or `<name>.lib` under
    /// MSVC).
    #[serde(rename = "library")]
    Library,
    /// A shared library other targets link (`lib<name>.so`,
    /// `lib<name>.dylib`, or `<name>.dll` with its import library).
    #[serde(rename = "shared-library")]
    SharedLibrary,
    /// A file a program loads while it runs (`<name>.so`, or
    /// `<name>.dll` on Windows).  No link takes it.
    #[serde(rename = "plugin")]
    Plugin,
    /// A header-only library.  Has no translation units of its own;
    /// the planner emits no compile or archive actions, and consumers
    /// pick up its `include_dirs` through the dependency graph.
    #[serde(rename = "header-only")]
    HeaderOnly,
    /// A linked executable.  Built by default by `cabin build`.
    #[serde(rename = "executable")]
    Executable,
    /// A test executable.  Built and run by `cabin test`.  Excluded
    /// from the default `cabin build` selection.
    #[serde(rename = "test")]
    Test,
    /// An example executable.  Excluded from the default
    /// `cabin build` selection.  The only way an example
    /// reaches the build graph is as a transitive dep of another
    /// selected target.
    #[serde(rename = "example")]
    Example,
}

crate::impl_serde!(Serialize, Deserialize for TargetKind);

#[verus_verify]
impl TargetKind {
    #[verus_spec(name =>
        ensures name@ == match self {
            Self::Library => "library"@,
            Self::SharedLibrary => "shared-library"@,
            Self::Plugin => "plugin"@,
            Self::HeaderOnly => "header-only"@,
            Self::Executable => "executable"@,
            Self::Test => "test"@,
            Self::Example => "example"@,
        },
    )]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::SharedLibrary => "shared-library",
            Self::Plugin => "plugin",
            Self::HeaderOnly => "header-only",
            Self::Executable => "executable",
            Self::Test => "test",
            Self::Example => "example",
        }
    }

    /// All kinds, in declaration order.  Useful for error messages that list
    /// the supported types.
    #[verus_spec(kinds =>
        ensures
            kinds@ == seq![
                Self::Library, Self::SharedLibrary, Self::Plugin, Self::HeaderOnly,
                Self::Executable, Self::Test, Self::Example,
            ],
            forall|kind: TargetKind| kinds@.contains(kind),
    )]
    pub const fn all() -> &'static [TargetKind] {
        &[
            Self::Library,
            Self::SharedLibrary,
            Self::Plugin,
            Self::HeaderOnly,
            Self::Executable,
            Self::Test,
            Self::Example,
        ]
    }

    /// Whether this kind produces an executable (linked binary).
    /// Library kinds return `false`.
    #[verus_spec(yes => ensures yes == (self is Executable || self is Test || self is Example))]
    pub const fn produces_executable(self) -> bool {
        matches!(self, Self::Executable | Self::Test | Self::Example)
    }

    /// Whether this kind produces a static-archive library.
    #[verus_spec(yes => ensures yes == self is Library)]
    pub const fn produces_archive(self) -> bool {
        matches!(self, Self::Library)
    }

    /// Whether this kind produces a shared library.
    #[verus_spec(yes => ensures yes == self is SharedLibrary)]
    pub const fn produces_shared_library(self) -> bool {
        matches!(self, Self::SharedLibrary)
    }

    /// Whether this kind produces a file a program loads while it
    /// runs: a shared library or a plugin.
    #[verus_spec(yes => ensures yes == (self is SharedLibrary || self is Plugin))]
    pub const fn is_loaded(self) -> bool {
        matches!(self, Self::SharedLibrary | Self::Plugin)
    }

    /// Whether this kind produces a file other targets' links take:
    /// a static archive or a shared library.
    #[verus_spec(yes => ensures yes == (self is Library || self is SharedLibrary))]
    pub const fn is_linkable(self) -> bool {
        self.produces_archive() || self.produces_shared_library()
    }

    /// Whether this kind is a header-only library (no compile/
    /// archive actions; consumers pick up `include_dirs`).
    #[verus_spec(yes => ensures yes == self is HeaderOnly)]
    pub const fn is_header_only(self) -> bool {
        matches!(self, Self::HeaderOnly)
    }

    /// Whether this kind is "library-like" - a static-archive,
    /// shared, or header-only library.  These are the kinds that
    /// carry a public interface (include dirs, interface standards)
    /// to their consumers, as opposed to executable-like kinds.
    #[verus_spec(yes => ensures yes == (self is Library || self is SharedLibrary || self is HeaderOnly))]
    pub const fn is_library_like(self) -> bool {
        self.is_linkable() || self.is_header_only()
    }

    /// Whether ordinary `cabin build` selects this kind by default.
    /// Dev-only kinds (`test` / `example`) are excluded
    /// from the default set: tests are built by `cabin test`,
    /// and examples only reach the build graph as a
    /// transitive dep of another selected target.
    ///
    /// Header-only libraries are included so the dependency
    /// closure walk reaches them; the planner emits no compile or
    /// archive actions for them.
    #[verus_spec(yes => ensures yes == !(self is Test || self is Example))]
    pub const fn is_default_buildable(self) -> bool {
        matches!(
            self,
            Self::Library
                | Self::SharedLibrary
                | Self::Plugin
                | Self::HeaderOnly
                | Self::Executable
        )
    }

    /// Whether this kind is a *development-only* target - a target
    /// that exists to support workspace development but is not part
    /// of the package's public surface.  Production callers use this
    /// to decide whether dev-dependencies should be activated and
    /// whether the target may be run by `cabin test`.
    #[verus_spec(yes => ensures yes == (self is Test || self is Example))]
    pub const fn is_dev_only(self) -> bool {
        matches!(self, Self::Test | Self::Example)
    }

    /// Whether `cabin test` runs this kind after building it.  Today
    /// only `test` runs; `example` is build-only.
    #[verus_spec(yes => ensures yes == self is Test)]
    pub const fn is_test(self) -> bool {
        matches!(self, Self::Test)
    }
}

impl std::fmt::Display for TargetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One declared entry of a target's `deps` array.
///
/// The manifest accepts two spellings: a bare reference string
/// (`"foo"`, `"pkg:target"`), which declares a *private* edge, and
/// the table form (`{ name = "foo", public = true }`), which
/// additionally sets the per-edge visibility.  Both forms keep the
/// reference exactly as written; alias resolution (bare `foo` ->
/// a library-like target of the `foo` dependency) happens in
/// `cabin-build` against a concrete package graph, and the resolved
/// edge carries this declaration's visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct TargetDep {
    /// Raw target reference exactly as written in the manifest -
    /// a bare name or a qualified `package:target`.  See
    /// [`Target::deps`] for why this is a `String`, not a
    /// [`TargetName`].
    pub reference: String,
    /// Whether this edge re-exports the dependency's consumer
    /// interface (include directories, interface definitions and
    /// standards) to the target's own consumers.  A private edge
    /// applies it to this target's compiles only.
    pub public: bool,
}

impl TargetDep {
    /// A private edge to `reference` - the meaning of the string
    /// shorthand in manifests.
    pub fn private(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
            public: false,
        }
    }
}

impl From<&str> for TargetDep {
    fn from(reference: &str) -> Self {
        Self::private(reference)
    }
}

// The serialized shape mirrors the manifest surface: a private
// edge is a bare string and a public edge is the
// `{ name, public }` table.  The `cabin metadata` JSON view emits
// this shape too.
impl Serialize for TargetDep {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if self.public {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(2))?;
            map.serialize_entry("name", &self.reference)?;
            map.serialize_entry("public", &self.public)?;
            map.end()
        } else {
            serializer.serialize_str(&self.reference)
        }
    }
}

// Hand-rolled Deserialize so the table form reports its own typed
// errors (including the `deny_unknown_fields` "unknown field
// `<name>`" message); an untagged derive would collapse every
// failure to "data did not match any variant".
impl<'de> Deserialize<'de> for TargetDep {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TargetDepTable {
            name: String,
            #[serde(default)]
            public: bool,
        }

        struct TargetDepVisitor;

        impl<'de> serde::de::Visitor<'de> for TargetDepVisitor {
            type Value = TargetDep;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a target reference string or a `{ name, public }` table")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(TargetDep::private(v))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(TargetDep::private(v))
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let table =
                    TargetDepTable::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(TargetDep {
                    reference: table.name,
                    public: table.public,
                })
            }
        }

        deserializer.deserialize_any(TargetDepVisitor)
    }
}

/// A buildable unit within a package.
// Independent switches, each a field of the manifest.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Target")]
#[verus_verify]
pub struct Target {
    pub name: TargetName,
    pub kind: TargetKind,
    #[serde(default)]
    pub sources: Vec<Utf8PathBuf>,
    #[serde(default)]
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Preprocessor definitions for this target's own compiles only.
    #[serde(default)]
    pub defines: Vec<String>,
    /// Preprocessor definitions for consumers' compiles, not this
    /// target's own: each `NAME` or `NAME=value` reaches the targets
    /// that depend on this one, and their consumers along public
    /// edges.  The manifest parser enforces the grammar and the
    /// library-like kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interface_defines: Vec<String>,
    /// Explicit references to the linked targets.  A bare name
    /// resolves to a same-package target first, then to a
    /// dependency package's *sole* library / header-only target,
    /// whatever it is named, or to the sole one of several that
    /// declares no `required-features`; every other cross-package
    /// reference is the qualified `package:target` form.  Any other
    /// dependency declaring several library-like targets makes the
    /// bare form ambiguous (a hard error naming the qualified
    /// candidates), and one declaring none cannot be referenced bare
    /// at all.  Resolution against a concrete package graph lives in
    /// `cabin-build`, not here.
    ///
    /// References are stored as raw strings, not [`TargetName`], because
    /// the qualified `package:target` form contains a `:` that the
    /// path-safe target-name grammar rejects.  Validation happens at
    /// resolution time against the already-validated package / target
    /// graph; dep strings never flow directly into a filesystem path.
    /// Each entry also carries the declared per-edge visibility - see
    /// [`TargetDep`].
    #[serde(default)]
    pub deps: Vec<TargetDep>,
    /// Package features that must all be enabled for this target
    /// to be built or used.  Entries name features declared in the
    /// owning package's `[features]` table;
    /// [`Package::with_config`] rejects unknown names.  Default
    /// target enumeration skips a target whose required features
    /// are not enabled; naming one explicitly (a `deps` entry, a
    /// manifest-target selector, `cabin test --test`) is a hard
    /// error instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<String>,
    /// Per-target `c-standard` / `cxx-standard` /
    /// `interface-c-standard` / `interface-cxx-standard` overrides.
    /// Interface fields are only meaningful on `library` /
    /// `header-only` kinds; the manifest parser rejects them on
    /// executable-like targets.
    #[serde(default, skip_serializing_if = "LanguageStandardSettings::is_empty")]
    pub language: LanguageStandardSettings,
    /// Native-library identity this target claims (`links = "z"`).
    /// An explicit opt-in, never derived from the target name:
    /// target names are artifact stems, while a `links` value names
    /// the native library the target embodies (a target `ssl` may
    /// link `"openssl"`).  Cabin checks the program
    /// and its build tools separately.  Within each context, two
    /// distinct packages cannot claim the same identity, even
    /// through private dependencies.  Only `library` and
    /// `shared-library` targets may claim one; `Package` validation
    /// enforces the grammar, the kind gate, and per-package claim
    /// uniqueness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<String>,
    /// Sources added on the platforms a `[target.'cfg(...)'.sources]`
    /// table names, in manifest order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_sources: Vec<ConditionalSources>,
    /// Interface definitions added on the platforms a
    /// `[target.'cfg(...)'.interface-defines]` table names, in manifest
    /// order; see [`Target::interface_defines_for`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_interface_defines: Vec<ConditionalInterfaceDefines>,
    /// Instruction sets one of the target's C or C++ sources, keyed by
    /// its declared path, may use beyond the platform baseline.  They
    /// reach that source's compile only, never its siblings or
    /// consumers, so the code that uses them must sit behind a runtime
    /// CPU check.  `Package` validation requires each key to name a
    /// declared C or C++ source.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub instruction_sets: BTreeMap<Utf8PathBuf, Vec<InstructionSet>>,
    /// How the target's own C and C++ compiles may contract
    /// floating-point operations; `None` leaves it to the compiler.
    /// Never reaches a consumer's compiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp_contract: Option<FpContract>,
    /// Whether the target's own C and C++ compiles keep floating-point
    /// variables in memory, so none carries the excess precision of a
    /// register wider than its type.  Never reaches a consumer's
    /// compiles.
    #[serde(default, skip_serializing_if = "is_false")]
    pub float_store: bool,
    /// Whether the target's own compiles, Objective-C and
    /// Objective-C++ included, may assume that no two pointers of
    /// unrelated types address the same object, as the languages allow.
    /// Never reaches a consumer's compiles.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub strict_aliasing: bool,
    /// Whether signed integers wrap around when they overflow in the
    /// target's own C and Objective-C compiles, instead of leaving the
    /// behavior undefined.  Refused beside C++ sources, and never
    /// reaches a consumer's compiles.
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrapv: bool,
    /// Whether the target's own Objective-C and Objective-C++ compiles
    /// use automatic reference counting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub objc_arc: bool,
    /// Direct C++ header imports by source or importing header.
    /// See [`header_path`] for package, generated and system names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub header_units: BTreeMap<String, Vec<String>>,
    /// The headers the target's sources compile after, precompiled
    /// (`c-pch`, `cxx-pch`, `pch-exclude`).
    #[serde(default, skip_serializing_if = "PrecompiledHeaders::is_empty")]
    pub pch: PrecompiledHeaders,
}

crate::impl_serde!(Serialize, Deserialize for Target);

/// A target's precompiled headers: one header per language, which the
/// build precompiles and every C or C++ source of the target, other
/// than those `exclude` names, compiles after.  Private to the target:
/// no dependent sees them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "PrecompiledHeaders")]
#[verus_verify]
pub struct PrecompiledHeaders {
    /// `c-pch`, relative to the package root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c: Option<Utf8PathBuf>,
    /// `cxx-pch`, relative to the package root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cxx: Option<Utf8PathBuf>,
    /// `pch-exclude`: declared sources that compile without one.
    /// `Package` validation requires each to name a declared C or C++
    /// source.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub exclude: BTreeSet<Utf8PathBuf>,
}

crate::impl_serde!(Serialize, Deserialize for PrecompiledHeaders);

impl PrecompiledHeaders {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The header the target's `language` sources compile after.
    #[must_use]
    pub fn header(&self, language: crate::SourceLanguage) -> Option<&Utf8PathBuf> {
        match language {
            crate::SourceLanguage::C => self.c.as_ref(),
            crate::SourceLanguage::Cxx => self.cxx.as_ref(),
        }
    }

    /// Both headers, as declared: files a package must carry.
    pub fn headers(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.c.iter().chain(&self.cxx)
    }
}

/// An x86 instruction-set extension a source may use beyond the
/// platform baseline.  Each name is the GCC/Clang feature flag's
/// (`-m<name>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(remote = "InstructionSet", rename_all = "lowercase")]
#[verus_verify]
pub enum InstructionSet {
    Sse2,
    Sse3,
    Ssse3,
    #[serde(rename = "sse4.1")]
    Sse41,
    #[serde(rename = "sse4.2")]
    Sse42,
    Avx,
    F16c,
    Fma,
    Avx2,
    Avx512f,
    Avx512cd,
    Avx512bw,
    Avx512dq,
    Avx512vl,
}

crate::impl_serde!(Serialize, Deserialize for InstructionSet);

verus! {

#[cfg(verus_only)]
impl vstd::std_specs::cmp::PartialEqSpecImpl for InstructionSet {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

pub open spec fn instruction_set_name(set: InstructionSet) -> Seq<char> {
    match set {
        InstructionSet::Sse2 => "sse2"@,
        InstructionSet::Sse3 => "sse3"@,
        InstructionSet::Ssse3 => "ssse3"@,
        InstructionSet::Sse41 => "sse4.1"@,
        InstructionSet::Sse42 => "sse4.2"@,
        InstructionSet::Avx => "avx"@,
        InstructionSet::F16c => "f16c"@,
        InstructionSet::Fma => "fma"@,
        InstructionSet::Avx2 => "avx2"@,
        InstructionSet::Avx512f => "avx512f"@,
        InstructionSet::Avx512cd => "avx512cd"@,
        InstructionSet::Avx512bw => "avx512bw"@,
        InstructionSet::Avx512dq => "avx512dq"@,
        InstructionSet::Avx512vl => "avx512vl"@,
    }
}

} // verus!

impl InstructionSet {
    #[verus_spec(text => ensures text@ == instruction_set_name(self))]
    pub fn as_str(self) -> &'static str {
        match self {
            InstructionSet::Sse2 => "sse2",
            InstructionSet::Sse3 => "sse3",
            InstructionSet::Ssse3 => "ssse3",
            InstructionSet::Sse41 => "sse4.1",
            InstructionSet::Sse42 => "sse4.2",
            InstructionSet::Avx => "avx",
            InstructionSet::F16c => "f16c",
            InstructionSet::Fma => "fma",
            InstructionSet::Avx2 => "avx2",
            InstructionSet::Avx512f => "avx512f",
            InstructionSet::Avx512cd => "avx512cd",
            InstructionSet::Avx512bw => "avx512bw",
            InstructionSet::Avx512dq => "avx512dq",
            InstructionSet::Avx512vl => "avx512vl",
        }
    }
}

/// A target's `fp-contract` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(remote = "FpContract", rename_all = "lowercase")]
#[verus_verify]
pub enum FpContract {
    /// Never fuse a multiply and an add (or other operations) into one
    /// contracted operation such as an FMA instruction.
    Off,
}

crate::impl_serde!(Serialize for FpContract);

#[verus_verify]
impl FpContract {
    /// The setting the manifest spells `value`: `off` is the only one.
    #[verus_spec(setting => ensures setting == if value@ == "off"@ { Some(Self::Off) } else { None })]
    fn named(value: &str) -> Option<Self> {
        if value == "off" {
            Some(Self::Off)
        } else {
            None
        }
    }
}

// By hand, so a value of the wrong type also names the accepted one.
impl<'de> Deserialize<'de> for FpContract {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FpContractVisitor;
        impl serde::de::Visitor<'_> for FpContractVisitor {
            type Value = FpContract;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`off`")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<FpContract, E> {
                FpContract::named(value).ok_or_else(|| E::unknown_variant(value, &["off"]))
            }
        }
        deserializer.deserialize_str(FpContractVisitor)
    }
}

/// One `[target.'cfg(...)'.sources]` entry: sources a target compiles
/// only on platforms where `condition` holds.  The condition is
/// platform-only; the parser rejects feature and compiler leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "ConditionalSources")]
#[verus_verify]
pub struct ConditionalSources {
    pub condition: Condition,
    pub sources: Vec<Utf8PathBuf>,
}

crate::impl_serde!(Serialize, Deserialize for ConditionalSources);

verus! {

pub open spec fn platform_rows(rows: Seq<ConditionalSources>) -> bool {
    forall|i: int| 0 <= i < rows.len()
        ==> crate::condition::platform_only(#[trigger] rows[i].condition)
}

/// The additional lists in manifest order, retaining every occurrence.
pub open spec fn matching_sources<'a>(
    rows: Seq<ConditionalSources>, start: int, p: TargetPlatform,
) -> Seq<&'a Utf8PathBuf>
    recommends
        0 <= start,
        forall|i: int| start <= i < rows.len()
            ==> crate::condition::platform_only(#[trigger] rows[i].condition),
    decreases rows.len() - start,
{
    if start >= rows.len() {
        Seq::empty()
    } else {
        let tail = matching_sources(rows, start + 1, p);
        if crate::condition::applies(rows[start].condition, p) {
            rows[start].sources@.as_ref() + tail
        } else {
            tail
        }
    }
}

/// Source paths for a platform, in manifest order.
pub struct Sources<'a> {
    current: &'a [Utf8PathBuf],
    rows: &'a [ConditionalSources],
    start: usize,
    platform: &'a TargetPlatform,
}

impl<'a> Sources<'a> {
    pub closed spec fn rest(&self) -> Seq<&'a Utf8PathBuf> {
        self.current@.as_ref() + matching_sources(self.rows@, self.start as int, *self.platform)
    }

    pub fn new(
        base: &'a [Utf8PathBuf], rows: &'a [ConditionalSources], platform: &'a TargetPlatform,
    ) -> (it: Self)
        ensures
            platform_rows(rows@) ==> (
                it.obeys_prophetic_iter_laws()
                && it.remaining() == base@.as_ref() + matching_sources(rows@, 0, *platform)
            ),
    {
        Self { current: base, rows, start: 0, platform }
    }
}

#[cfg(verus_only)]
impl<'a> vstd::std_specs::iter::IteratorSpecImpl for Sources<'a> {
    closed spec fn obeys_prophetic_iter_laws(&self) -> bool {
        platform_rows(self.rows@)
    }

    #[verifier::prophetic]
    open spec fn remaining(&self) -> Seq<Self::Item> {
        self.rest()
    }

    #[verifier::prophetic]
    closed spec fn produces(&self) -> Seq<bool> {
        Seq::new(self.rest().len(), |_: int| true)
    }

    closed spec fn decrease(&self) -> Option<nat> {
        Some(self.rest().len())
    }

    #[verifier::prophetic]
    closed spec fn peek(&self, index: int) -> Option<Self::Item> {
        if 0 <= index < self.rest().len() { Some(self.rest()[index]) } else { None }
    }
}

impl<'a> Iterator for Sources<'a> {
    type Item = &'a Utf8PathBuf;

    fn next(&mut self) -> Option<Self::Item> {
        while self.current.is_empty() && self.start < self.rows.len()
            invariant
                self.rows == old(self).rows,
                self.platform == old(self).platform,
                platform_rows(self.rows@) ==> self.rest() == old(self).rest(),
            decreases self.rows@.len() - self.start,
        {
            let row = &self.rows[self.start];
            self.start += 1;
            if row.condition.on_platform(self.platform) {
                self.current = &row.sources;
            }
        }
        let (first, tail) = self.current.split_first()?;
        self.current = tail;
        Some(first)
    }
}

} // verus!

/// One `[target.'cfg(...)'.interface-defines]` entry: interface
/// definitions a library's consumers compile with only on platforms
/// where `condition` holds.  The condition is platform-only; the parser
/// rejects feature and compiler leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "ConditionalInterfaceDefines")]
#[verus_verify]
pub struct ConditionalInterfaceDefines {
    pub condition: Condition,
    pub defines: Vec<String>,
}

crate::impl_serde!(Serialize, Deserialize for ConditionalInterfaceDefines);

verus! {

/// The macro each entry of `defines` names.
spec fn macro_keys(defines: Seq<&String>) -> Seq<Seq<char>> {
    defines.map_values(|d: &String| crate::build_flags::macro_key(d@))
}

/// Keep the first position of a macro, with its most recent definition.
fn apply_interface_define<'a>(defines: &mut Vec<&'a String>, define: &'a String)
    ensures
        final(defines)@ == match macro_keys(old(defines)@).index_of_first(
            crate::build_flags::macro_key(define@),
        ) {
            Some(i) => old(defines)@.update(i, define),
            None => old(defines)@.push(define),
        },
{
    let name = crate::macro_name(define);
    let ghost keys = macro_keys(defines@);
    let mut i = 0;
    while i < defines.len()
        invariant
            i <= defines.len(),
            defines@ == old(defines)@,
            keys == macro_keys(defines@),
            name@ == crate::build_flags::macro_key(define@),
            forall|j: int| 0 <= j < i ==> #[trigger] keys[j] != name@,
        decreases defines.len() - i,
    {
        if crate::macro_name(defines[i]) == name {
            proof {
                assert(keys[i as int] == name@);
                keys.index_of_first_ensures(name@);
            }
            defines[i] = define;
            return;
        }
        i += 1;
    }
    proof {
        keys.index_of_first_ensures(name@);
    }
    defines.push(define);
}

/// `define` is the last of `entries` to define its macro.
spec fn last_definition(entries: Seq<&String>, define: &String) -> bool {
    exists|i: int| {
        &&& 0 <= i < entries.len()
        &&& #[trigger] entries[i] == define
        &&& forall|j: int| i < j < entries.len() ==> #[trigger] macro_keys(entries)[j] != macro_keys(entries)[i]
    }
}

/// `a` is named in `keys` before any `b`.
spec fn named_before(keys: Seq<Seq<char>>, a: Seq<char>, b: Seq<char>) -> bool {
    exists|i: int| 0 <= i < keys.len() && #[trigger] keys[i] == a && forall|j: int| 0 <= j <= i ==> #[trigger] keys[j] != b
}

/// `defines` holds every macro of `entries` once, with its last
/// definition, in the order the macros first appear.
spec fn layered(entries: Seq<&String>, defines: Seq<&String>) -> bool {
    &&& forall|i: int| 0 <= i < entries.len() ==> macro_keys(defines).contains(#[trigger] macro_keys(entries)[i])
    &&& forall|p: int| 0 <= p < defines.len() ==> last_definition(entries, #[trigger] defines[p])
    &&& forall|p: int, q: int| 0 <= p < q < defines.len() ==> named_before(
        macro_keys(entries), #[trigger] macro_keys(defines)[p], #[trigger] macro_keys(defines)[q],
    )
}

fn layer_interface_defines<'a>(entries: &[&'a String]) -> (defines: Vec<&'a String>)
    ensures
        layered(entries@, defines@),
{
    hide(layered);
    let mut defines: Vec<&'a String> = Vec::new();
    let mut n = 0;
    assert(layered(entries@.take(0), defines@)) by { reveal(layered); }
    while n < entries.len()
        invariant
            n <= entries.len(),
            layered(entries@.take(n as int), defines@),
        decreases entries.len() - n,
    {
        let ghost before = defines@;
        apply_interface_define(&mut defines, entries[n]);
        proof {
            lemma_layer(entries@.take(n as int), before, entries@[n as int]);
            assert(entries@.take(n + 1) =~= entries@.take(n as int).push(entries@[n as int]));
        }
        n += 1;
    }
    proof {
        assert(entries@.take(n as int) =~= entries@);
    }
    defines
}

proof fn lemma_layer(entries: Seq<&String>, defines: Seq<&String>, define: &String)
    requires
        layered(entries, defines),
    ensures
        layered(
            entries.push(define),
            match macro_keys(defines).index_of_first(crate::build_flags::macro_key(define@)) {
                Some(i) => defines.update(i, define),
                None => defines.push(define),
            },
        ),
{
    let key = crate::build_flags::macro_key(define@);
    let had = macro_keys(defines);
    let keys = macro_keys(entries);
    let all = entries.push(define);
    let now = macro_keys(all);
    had.index_of_first_ensures(key);
    assert(now =~= keys.push(key));
    let next = match had.index_of_first(key) {
        Some(i) => defines.update(i, define),
        None => defines.push(define),
    };
    let have = macro_keys(next);
    match had.index_of_first(key) {
        Some(i) => assert(have =~= had),
        None => assert(have =~= had.push(key)),
    }
    assert forall|i: int| 0 <= i < all.len() implies have.contains(#[trigger] now[i]) by {
        if i < entries.len() {
            assert(had.contains(keys[i]));
            let p = had.index_of(keys[i]);
            assert(have[p] == keys[i]);
        } else if had.index_of_first(key) is None {
            assert(have[had.len() as int] == key);
        }
    }
    assert forall|p: int| 0 <= p < next.len() implies last_definition(all, #[trigger] next[p]) by {
        if next[p] == define {
            assert(all[entries.len() as int] == define);
        } else {
            assert(last_definition(entries, defines[p]));
            let i = choose|i: int| 0 <= i < entries.len() && #[trigger] entries[i] == defines[p]
                && forall|j: int| i < j < entries.len() ==> #[trigger] macro_keys(entries)[j] != macro_keys(entries)[i];
            assert(all[i] == next[p]);
            assert(had[p] == keys[i]);
            assert(now[i] != key) by {
                if let Some(first) = had.index_of_first(key) {
                    if p < first { assert(had[p] != key); } else { assert(named_before(keys, had[first], had[p])); }
                }
            }
            assert forall|j: int| i < j < all.len() implies #[trigger] now[j] != now[i] by {
                if j < entries.len() { assert(now[j] == keys[j]); }
            }
        }
    }
    assert forall|p: int, q: int| 0 <= p < q < next.len() implies named_before(
        now, #[trigger] have[p], #[trigger] have[q],
    ) by {
        if q < had.len() {
            assert(named_before(keys, had[p], had[q]));
            let i = choose|i: int| 0 <= i < keys.len() && #[trigger] keys[i] == had[p] && forall|j: int| 0 <= j <= i ==> #[trigger] keys[j] != had[q];
            assert(now[i] == have[p]);
        } else {
            assert(last_definition(entries, defines[p]));
            let i = choose|i: int| 0 <= i < entries.len() && #[trigger] entries[i] == defines[p]
                && forall|j: int| i < j < entries.len() ==> #[trigger] macro_keys(entries)[j] != macro_keys(entries)[i];
            assert(now[i] == keys[i] && keys[i] == have[p]);
            assert forall|j: int| 0 <= j <= i implies #[trigger] now[j] != have[q] by {
                assert(now[j] == keys[j]);
                assert(had.contains(keys[j]));
                assert(!had.contains(key));
            }
        }
    }
}

} // verus!

impl Target {
    /// The interface definitions the target's consumers compile with on
    /// `platform`: `interface_defines`, then each matching conditional
    /// list in manifest order.  A later entry for a macro an earlier one
    /// defines replaces that entry, so each macro has one value.
    pub fn interface_defines_for(&self, platform: &TargetPlatform) -> Vec<&String> {
        let ctx = ConditionContext::platform_only(platform);
        let matching = (self.conditional_interface_defines.iter())
            .filter(|c| c.condition.evaluate(&ctx))
            .flat_map(|c| &c.defines);
        let entries: Vec<&String> = self.interface_defines.iter().chain(matching).collect();
        layer_interface_defines(&entries)
    }

    /// Every source the target declares, whatever its condition:
    /// what validation, packaging, and verification must cover so a
    /// manifest means the same thing on every host.
    pub fn declared_sources(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.sources
            .iter()
            .chain(self.conditional_sources.iter().flat_map(|c| &c.sources))
    }

    /// Whether any source the target declares, whatever its condition,
    /// is a `language` one.
    pub fn has_sources_of(&self, language: crate::SourceLanguage) -> bool {
        self.declared_sources()
            .any(|source| crate::classify_source(source) == Some(language))
    }

    /// Files the source tree must supply and a clean must protect.
    pub fn declared_inputs(&self) -> impl Iterator<Item = &camino::Utf8Path> {
        self.declared_sources()
            .chain(self.pch.headers())
            .map(Utf8PathBuf::as_path)
            .chain(
                self.header_units
                    .values()
                    .flatten()
                    .filter_map(|path| package_header(path))
                    .map(camino::Utf8Path::new),
            )
    }

    /// The sources the target compiles on `platform`.
    pub fn sources_for<'a>(
        &'a self,
        platform: &'a TargetPlatform,
    ) -> impl Iterator<Item = &'a Utf8PathBuf> {
        Sources::new(&self.sources, &self.conditional_sources, platform)
    }

    /// The subset of this target's `required-features` that is not
    /// in `enabled`, in declaration order.  Empty when the target
    /// is buildable under the given feature set.
    pub fn missing_required_features(&self, enabled: &BTreeSet<String>) -> Vec<String> {
        missing_features(&self.required_features, enabled)
    }
}

verus! {

/// String ordering must be lawful and the standard library must
/// preserve the enabled set's tree invariant.
fn missing_features(required: &[String], enabled: &BTreeSet<String>) -> (missing: Vec<String>)
    ensures
        obeys_cmp::<String>() && btree_set_inv(enabled) ==> {
            &&& missing@.map_values(|s: String| s@)
                == required@.map_values(|s: String| s@).filter(
                    |name: Seq<char>| !enabled.deep_view().contains(name))
            &&& (missing@.len() == 0 <==> forall|i: int| 0 <= i < required@.len()
                ==> enabled.deep_view().contains(#[trigger] required@[i]@))
        },
{
    broadcast use vstd::std_specs::btree::lemma_btree_set_contains_ensures_if_obeys_cmp_deep_eq;
    proof {
        reveal(vstd::laws_cmp::obeys_cmp_ord);
        reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
        assert(obeys_cmp::<String>() ==> vstd::laws_cmp::obeys_cmp_deep_eq::<String>());
    }
    let ghost names = required@.map_values(|s: String| s@);
    let ghost absent = |name: Seq<char>| !enabled.deep_view().contains(name);
    let mut missing = Vec::new();
    for feature in features: required
        invariant
            names == required@.map_values(|s: String| s@),
            absent == (|name: Seq<char>| !enabled.deep_view().contains(name)),
            obeys_cmp::<String>() ==> vstd::laws_cmp::obeys_cmp_deep_eq::<String>(),
            obeys_cmp::<String>() && btree_set_inv(enabled) ==> {
                &&& missing@.map_values(|s: String| s@) == names.take(features.index()).filter(absent)
                &&& (missing@.len() == 0 <==> forall|i: int| 0 <= i < features.index()
                    ==> enabled.deep_view().contains(#[trigger] required@[i]@))
            },
    {
        proof {
            let i = features.index();
            assert(*feature == required@[i]);
            assert(names[i] == feature@);
            assert(names.take(i + 1) =~= names.take(i).push(feature@));
            names.take(i).lemma_filter_push(feature@, absent);
        }
        if !enabled.contains(feature) {
            let ghost before = missing@.map_values(|s: String| s@);
            missing.push(feature.clone());
            assert(missing@.map_values(|s: String| s@) =~= before.push(feature@));
        }
    }
    assert(names.take(names.len() as int) =~= names);
    missing
}

} // verus!

fn default_true() -> bool {
    true
}

/// A package-level Cabin dependency declared in `[dependencies]`,
/// `[dev-dependencies]`, or `[build-dependencies]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Dependency")]
#[verus_verify]
pub struct Dependency {
    /// The dependency alias used in the manifest.  The alias must
    /// equal the depended-on package's `[package].name`.
    pub name: PackageName,
    pub source: DependencySource,
    /// Which manifest section the dependency was declared in.  Defaults
    /// to [`DependencyKind::Normal`].
    #[serde(default, skip_serializing_if = "DependencyKind::is_normal")]
    pub kind: DependencyKind,
    /// Whether the dependency is optional.  Optional dependencies
    /// only enter ordinary resolution / fetch / build when a
    /// feature enables them via `dep:<name>` or
    /// `<name>/<feature>`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    /// Features requested on the dependency package by this edge.
    /// Stored as the raw manifest strings; the feature resolver
    /// validates them against the depended-on package's
    /// `[features]` table.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Whether this edge requests the dependency package's
    /// `default` feature.  Defaults to `true`. `default-features =
    /// false` only narrows *this* edge - if another edge requests
    /// defaults for the same package, the unified result still
    /// includes them.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub default_features: bool,
    /// The condition from `[target.'cfg(...)'.<kind>]`, or `None` for an
    /// unconditional declaration. Resolution ignores this condition so
    /// one lockfile serves every platform. Builds evaluate it for the
    /// declaring package's platform (see [`Self::matches_platform`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<crate::Condition>,
    /// `ignore-interface-standard = true`: exempt exactly this
    /// dependency edge from the standard-compatibility check.  The
    /// check still reports the edge as unchecked; the field is
    /// deliberately per-edge only (no package-wide or global
    /// variant).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore_interface_standard: bool,
    /// A build dependency's `targets`: the targets the build machine
    /// builds instead of the dependency's default targets.  Empty
    /// means the default targets; always empty on other kinds.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub targets: BTreeSet<TargetName>,
}

crate::impl_serde!(Serialize, Deserialize for Dependency);

fn is_false<T>(value: &T) -> bool
where
    T: PartialEq + Default,
{
    *value == T::default()
}

fn is_true<T>(value: &T) -> bool
where
    T: PartialEq + Default + std::ops::Not<Output = T>,
{
    *value == !T::default()
}

impl Dependency {
    /// Whether this declaration is active for the given
    /// [`crate::TargetPlatform`].  Unconditional declarations
    /// are always active; conditional declarations are active
    /// iff their condition evaluates to `true`.
    #[verus_spec(active =>
        ensures match self.condition {
            None => active,
            Some(c) => crate::condition::platform_only(c)
                ==> active == crate::condition::applies(c, *platform),
        },
    )]
    pub fn matches_platform(&self, platform: &crate::TargetPlatform) -> bool {
        match &self.condition {
            None => true,
            Some(condition) => condition.on_platform(platform),
        }
    }
}

/// Which kind of dependency is declared.
///
/// The wire format mirrors the manifest section names: `"normal"`,
/// `"dev"`, `"build"`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(remote = "DependencyKind", rename_all = "lowercase")]
#[verus_verify]
pub enum DependencyKind {
    /// `[dependencies]`.  Linked into ordinary builds.
    #[default]
    Normal,
    /// `[dev-dependencies]`.  Declaration-only for ordinary
    /// commands; activated for the selected primary packages by
    /// `cabin test`.
    Dev,
    /// `[build-dependencies]`.  Resolved with the normal kind, but
    /// built in the build context: for the build machine, with
    /// features unified apart from the target context's.
    Build,
}

crate::impl_serde!(Serialize, Deserialize for DependencyKind);

impl DependencyKind {
    /// Stable lowercase label, matching the manifest section name.
    pub const fn as_str(self) -> &'static str {
        match self {
            DependencyKind::Normal => "normal",
            DependencyKind::Dev => "dev",
            DependencyKind::Build => "build",
        }
    }

    /// The manifest table an entry of this kind is declared under,
    /// spelled as a user writes it: the plain kind table, or the
    /// `[target.'cfg(...)'.<kind>]` form for an entry declared
    /// under `condition`.
    pub fn manifest_table(self, condition: Option<&crate::Condition>) -> String {
        let section = self.manifest_section();
        match condition {
            Some(condition) => {
                let table = section.trim_matches(['[', ']']);
                format!("[target.'cfg({condition})'.{table}]")
            }
            None => section.to_owned(),
        }
    }

    /// All kinds in canonical order. `cabin metadata` and the
    /// canonical package metadata both iterate kinds in this order
    /// so output stays deterministic.
    pub const fn all() -> &'static [DependencyKind] {
        &[
            DependencyKind::Normal,
            DependencyKind::Dev,
            DependencyKind::Build,
        ]
    }

    /// Whether this kind is included in the resolver / fetch /
    /// build pipeline by default.  Dev dependencies are excluded.
    #[verus_spec(resolved => ensures resolved == !(self is Dev))]
    pub const fn is_resolved_by_default(self) -> bool {
        matches!(self, DependencyKind::Normal | DependencyKind::Build)
    }

    /// Helper for `#[serde(skip_serializing_if = ...)]` so
    /// existing on-disk metadata that omits the `kind` field
    /// stays byte-identical for `[dependencies]`-only manifests.
    pub fn is_normal(&self) -> bool {
        matches!(self, DependencyKind::Normal)
    }

    /// The manifest section name (`[dependencies]`,
    /// `[dev-dependencies]`, `[build-dependencies]`) corresponding
    /// to this kind.  Used in error messages.
    pub const fn manifest_section(self) -> &'static str {
        match self {
            DependencyKind::Normal => "[dependencies]",
            DependencyKind::Dev => "[dev-dependencies]",
            DependencyKind::Build => "[build-dependencies]",
        }
    }
}

impl std::fmt::Display for DependencyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `[workspace.dependencies]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceDependency {
    /// A version requirement, or a path relative to the workspace
    /// root.  Never [`DependencySource::Workspace`].
    pub source: DependencySource,
    /// The version requirement as the manifest spells it: the parsed
    /// [`semver::VersionReq`] would respell it (`"0.2"` renders as
    /// `"^0.2"`).  `None` for a path.
    pub requirement: Option<String>,
    /// Features every entry that inherits this one asks for.
    pub features: Vec<String>,
    /// `default-features` for an entry that does not set its own.
    pub default_features: bool,
}

impl WorkspaceDependency {
    /// The features of an entry that inherits this one and lists
    /// `own` itself.
    #[must_use]
    pub fn features_with(&self, own: &[String]) -> Vec<String> {
        combined_features(self.features.clone(), own.to_vec())
    }

    /// The `default-features` of an entry that inherits this one and
    /// sets `own` itself.
    #[must_use]
    pub fn default_features_with(&self, own: Option<bool>) -> bool {
        own_or_shared(own, self.default_features)
    }
}

verus! {

/// A setting an entry writes itself wins, whichever way it differs from
/// the shared one.
fn own_or_shared(own: Option<bool>, shared: bool) -> (setting: bool)
    ensures
        own matches Some(own) ==> setting == own,
        own is None ==> setting == shared,
{
    own.unwrap_or(shared)
}

/// The features of an entry that lists `own` and inherits `shared`: the
/// shared ones, then those it adds, each once.  With nothing shared its
/// list stays as written, repeated names included, since the archived
/// manifest and the metadata must agree on it.
fn combined_features(shared: Vec<String>, own: Vec<String>) -> (features: Vec<String>)
    ensures
        features.deep_view() == if shared@.len() == 0 {
            own.deep_view()
        } else {
            own.deep_view().remove_duplicates(shared.deep_view())
        },
{
    if shared.is_empty() {
        return own;
    }
    let mut features = shared;
    merge_names(&mut features, own.as_slice());
    features
}

/// Append each of `wanted` that `names` lacks, once, in order.
pub fn merge_names(names: &mut Vec<String>, wanted: &[String])
    ensures
        final(names).deep_view() == wanted.deep_view().remove_duplicates(old(names).deep_view()),
        old(names).deep_view().is_prefix_of(final(names).deep_view()),
{
    let ghost before = names.deep_view();
    for name in items: wanted
        invariant
            before == old(names).deep_view(),
            names.deep_view() == wanted.deep_view().take(items.index() as int).remove_duplicates(before),
            before.is_prefix_of(names.deep_view()),
    {
        proof {
            let done = wanted.deep_view().take(items.index() as int);
            assert(wanted.deep_view().take(items.index() + 1) =~= done + seq![name@]);
            done.lemma_remove_duplicates_append(name@, before);
            done.lemma_remove_duplicates_properties(before);
            let listed = names.deep_view();
            assert(listed.contains(name@) ==> names@[listed.index_of(name@)]@ == name@);
            assert(forall|i: int| 0 <= i < names@.len() ==> listed[i] == (#[trigger] names@[i])@);
            assert(listed.push(name@) =~= listed + seq![name@]);
        }
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    assert(wanted.deep_view().take(wanted@.len() as int) =~= wanted.deep_view());
}

} // verus!

/// The workspace root's `[workspace.dependencies]` table, carried for
/// publish-time archive normalization.
pub type WorkspaceDependencies = BTreeMap<PackageName, WorkspaceDependency>;

/// Where a dependency is sourced from.
///
/// Covers [`DependencySource::Path`] for local path dependencies,
/// [`DependencySource::Version`] for registry-resolved versioned
/// dependencies, and [`DependencySource::Workspace`] for the
/// `{ workspace = true }` opt-in into the workspace's shared
/// dependency table.  The `Workspace` variant is an unresolved marker -
/// `cabin-workspace::load_workspace` rewrites it into the
/// matching `Path` / `Version` source from
/// `[workspace.dependencies]` before any consumer sees a
/// [`crate::Package`] returned from the workspace loader.  A
/// `Workspace` source reaching a planner or resolver means the
/// package was loaded outside `cabin-workspace`, a workspace
/// invariant violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "DependencySource")]
#[verus_verify]
pub enum DependencySource {
    /// Local path dependency.  The path is interpreted relative to the
    /// manifest directory of the package that declared the dependency;
    /// one that comes from `[workspace.dependencies]` is absolute.
    #[serde(rename = "path")]
    Path(Utf8PathBuf),
    /// Versioned registry dependency.  The requirement is matched against
    /// candidate versions during dependency resolution.
    #[serde(rename = "version")]
    Version(semver::VersionReq),
    /// `dep = { workspace = true }`.  An unresolved opt-in into
    /// the workspace's `[workspace.dependencies]` table, resolved
    /// by `load_workspace` before the `PackageGraph` is produced
    /// (see the enum docs).
    #[serde(rename = "workspace")]
    Workspace {
        /// The entry's own `default-features`; `None` leaves it to
        /// the shared entry.
        default_features: Option<bool>,
    },
}

crate::impl_serde!(Serialize, Deserialize for DependencySource);

/// Top-level validated package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Package {
    pub name: PackageName,
    pub version: semver::Version,
    pub targets: Vec<Target>,
    /// Cabin package dependencies declared under `[dependencies]`,
    /// `[dev-dependencies]`, or `[build-dependencies]`.  Each entry
    /// carries its [`DependencyKind`]; iteration order is sorted
    /// by `(kind, name)` so callers see deterministic output.
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    /// `[features]` declarations.  Empty if the manifest has
    /// no `[features]` table.
    #[serde(default, skip_serializing_if = "is_empty_features")]
    pub features: Features,
    /// `[profile.<name>]` declarations from the manifest, keyed
    /// by profile name.  Built-in profiles do not need to appear
    /// here; entries that match a built-in name override those
    /// defaults.  Empty for manifests with no profile tables, so
    /// older manifests stay byte-identical through round-tripping.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<ProfileName, ProfileDefinition>,
    /// `[toolchain]` plus any `[target.'cfg(...)'.toolchain]`
    /// overrides declared on this manifest.  Only the workspace
    /// root manifest's settings are honored; member manifests
    /// that declare a `[toolchain]` table are rejected by the
    /// workspace loader.
    #[serde(default, skip_serializing_if = "ToolchainSettings::is_empty")]
    pub toolchain: ToolchainSettings,
    /// `[profile]` plus any general or named
    /// `[target.'cfg(...)'.profile...]`
    /// declarations for this package.  Per-package by design - each
    /// package may add its own defines / include dirs / extra args.
    ///
    /// The raw compiler / linker flag arrays (`cflags` / `cxxflags`
    /// / `ldflags`) are honored only for local packages - the
    /// workspace root, its members, and `path` dependencies.  They
    /// are dropped for registry dependencies during flag resolution
    /// (see `resolve_build_flags`), because they are unvalidated and
    /// could otherwise smuggle build-time code-execution options
    /// such as `-fplugin=`. `defines` and `include_dirs` are
    /// validated and kept for every package.
    #[serde(default, skip_serializing_if = "ProfileSettings::is_empty")]
    pub build: ProfileSettings,
    /// `[package]`-level `c-standard` / `cxx-standard` /
    /// `interface-c-standard` / `interface-cxx-standard`
    /// declarations.  Honored for every package kind - unlike the
    /// raw flag escape hatches, a typed standard is a bounded
    /// correctness requirement, so registry packages keep theirs.
    #[serde(default, skip_serializing_if = "LanguageStandardSettings::is_empty")]
    pub language: LanguageStandardSettings,
    /// Workspace-root `[build] compiler-wrapper` declaration.
    /// Member manifests cannot declare build execution settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiler_wrapper: Option<CompilerWrapperRequest>,
    /// `[patch]` declarations on the workspace-root manifest.
    /// Member manifests cannot declare patches - the workspace
    /// loader rejects them - and `cabin package` refuses to
    /// archive a manifest with a non-empty `[patch]` table.
    /// Patches are *local development policy*, not package
    /// metadata.
    #[serde(default, skip_serializing_if = "PatchManifestSettings::is_empty")]
    pub patches: PatchManifestSettings,
    /// Optional `[package.upstream]` provenance declaration.  Inert
    /// for consumers - nothing in resolution, fetching, or building
    /// reads it - unless the registry stores the package as a recipe,
    /// which fetching rebuilds from the archive this pins; the
    /// registry's external verifier checks it against that archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<crate::UpstreamProvenance>,
    /// `[package] license` - the SPDX license expression the package
    /// declares.  `None` means unspecified, never "no license".
    /// Metadata only: nothing in resolution or building reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<crate::LicenseExpression>,
    #[serde(flatten)]
    pub display: crate::PackageDisplay,
    /// `[package] include` - the package-root-relative files and
    /// directories `cabin package` archives, besides the root
    /// manifest.  Empty archives the whole tree.  For a package that
    /// declares `upstream` it selects from the tree rebuilt from the
    /// upstream archive instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<Utf8PathBuf>,
    /// Which fields the manifest leaves to `[workspace.package]`.
    /// `cabin-workspace::load_workspace` fills them in and clears
    /// this.
    #[serde(skip)]
    pub inherited: InheritedPackageFields,
    /// [`WorkspacePackage::spelling`] of the workspace this package
    /// inherits a field from.  The archived manifest gets these
    /// spellings, as it keeps those of a package that declares the
    /// fields itself.
    #[serde(skip)]
    pub shared_spelling: BTreeMap<&'static str, String>,
}

/// The `[package]` fields written `<field> = { workspace = true }`.
/// While one is set, the matching [`Package`] field is a placeholder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
// Independent marks, one for each field that can be shared.
#[allow(clippy::struct_excessive_bools)]
#[verus_verify]
pub struct InheritedPackageFields {
    pub version: bool,
    pub license: bool,
    pub description: bool,
    pub repository: bool,
    pub homepage: bool,
    pub documentation: bool,
    pub keywords: bool,
}

verus! {

fn marker_field(
    inherited: InheritedPackageFields,
    language: &LanguageStandardSettings,
) -> (field: Option<&'static str>)
    ensures
        if inherited.version {
            field == Some("version")
        } else if inherited.license {
            field == Some("license")
        } else if inherited.description {
            field == Some("description")
        } else if inherited.repository {
            field == Some("repository")
        } else if inherited.homepage {
            field == Some("homepage")
        } else if inherited.documentation {
            field == Some("documentation")
        } else if inherited.keywords {
            field == Some("keywords")
        } else {
            field is Some <==> language.has_marker()
        },
{
    if inherited.version {
        Some("version")
    } else if inherited.license {
        Some("license")
    } else if inherited.description {
        Some("description")
    } else if inherited.repository {
        Some("repository")
    } else if inherited.homepage {
        Some("homepage")
    } else if inherited.documentation {
        Some("documentation")
    } else if inherited.keywords {
        Some("keywords")
    } else {
        language.workspace_marker_field()
    }
}

fn workspace_dependency(dependencies: &[Dependency]) -> (first: Option<&Dependency>)
    ensures
        match first {
            Some(first) => exists|at: int|
                #![trigger dependencies@[at]]
                0 <= at < dependencies@.len() && *first == dependencies@[at] && first.source
                    is Workspace && forall|i: int|
                    0 <= i < at ==> !((#[trigger] dependencies@[i]).source is Workspace),
            None => forall|i: int|
                0 <= i < dependencies@.len() ==> !((#[trigger] dependencies@[i]).source
                    is Workspace),
        },
{
    for dependency in iter: dependencies
        invariant
            forall|i: int|
                0 <= i < iter.index() ==> !((#[trigger] dependencies@[i]).source is Workspace),
    {
        if matches!(dependency.source, DependencySource::Workspace { .. }) {
            assert(*dependency == dependencies@[iter.index() as int]);
            return Some(dependency);
        }
    }
    None
}

} // verus!

/// The workspace root's `[workspace.package]` values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkspacePackage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<semver::Version>,
    /// The checked fields, with normalized URLs.  It never names files.
    #[serde(flatten)]
    pub display: crate::PackageDisplay,
    /// The TOML source of the value of each declared field.
    #[serde(skip)]
    pub spelling: BTreeMap<&'static str, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<crate::LicenseExpression>,
}

fn is_empty_features(f: &Features) -> bool {
    f.default.is_empty() && f.features.is_empty()
}

impl Package {
    /// Build a validated [`Package`] with no `[features]` table.
    ///
    /// Target-dep references (same-package, cross-package, or
    /// qualified `package:target`) are resolved by `cabin-build`
    /// against the full package graph, not here.
    ///
    /// # Errors
    /// Returns a [`ValidationError`] when validation fails: see
    /// [`Package::with_config`], which performs the checks.
    pub fn new(
        name: PackageName,
        version: semver::Version,
        targets: Vec<Target>,
        dependencies: Vec<Dependency>,
    ) -> Result<Self, ValidationError> {
        Self::with_config(PackageConfigInput {
            name,
            version,
            targets,
            dependencies,
            features: Features::default(),
        })
    }

    /// Build a validated [`Package`] with `[features]` declarations
    /// attached. `cabin-manifest` calls this after parsing the
    /// `[features]` table.
    ///
    /// # Errors
    /// Returns the [`ValidationError`] of the first failing check:
    /// [`ValidationError::DuplicateTargetName`] or
    /// [`ValidationError::TargetNamesDifferOnlyInCase`] for target
    /// names equal, or equal up to ASCII case;
    /// [`ValidationError::TargetIncludeDirIsAbsolute`] or
    /// [`ValidationError::TargetIncludeDirHasParent`] for a target
    /// include directory that is absolute or rooted, or has a `..`
    /// component;
    /// [`ValidationError::TargetControlCharacter`] for a control character
    /// in a target's define, include directory or precompiled header;
    /// [`ValidationError::InstructionSetsForUnknownSource`] for an
    /// `instruction-sets` key that is not a declared C or C++ source;
    /// [`ValidationError::InvalidHeaderUnitPath`],
    /// [`ValidationError::UnknownHeaderUnitImporter`],
    /// [`ValidationError::HeaderUnitsInModuleInterface`] or
    /// [`ValidationError::HeaderUnitsAfterPrecompiledHeader`] for an
    /// invalid path or importer in `header-units`;
    /// [`ValidationError::InvalidLinksValue`],
    /// [`ValidationError::LinksOnNonLibraryTarget`], or
    /// [`ValidationError::DuplicateTargetLinks`] for an invalid
    /// `links` value, a claim on a non-linkable target, or a
    /// duplicate claim;
    /// [`ValidationError::DuplicateDependency`] for a duplicate
    /// dependency within a kind;
    /// any error from validating the
    /// `[features]` table; or [`ValidationError::UnknownRequiredFeature`]
    /// for a target's `required-features`.
    pub fn with_config(input: PackageConfigInput) -> Result<Self, ValidationError> {
        let PackageConfigInput {
            name,
            version,
            targets,
            dependencies,
            features,
        } = input;
        Self::validate_targets(&targets)?;
        Self::validate_dependencies(&dependencies)?;
        features.validate()?;
        Self::validate_required_features(&targets, &features)?;
        Ok(Self {
            name,
            version,
            targets,
            dependencies,
            features,
            profiles: BTreeMap::new(),
            toolchain: ToolchainSettings::default(),
            build: ProfileSettings::default(),
            language: LanguageStandardSettings::default(),
            compiler_wrapper: None,
            patches: PatchManifestSettings::default(),
            upstream: None,
            license: None,
            display: crate::PackageDisplay::default(),
            include: Vec::new(),
            inherited: InheritedPackageFields::default(),
            shared_spelling: BTreeMap::new(),
        })
    }

    /// The first `[package]` field still waiting for its workspace
    /// value, if any.
    #[must_use]
    pub fn workspace_marker_field(&self) -> Option<&'static str> {
        marker_field(self.inherited, &self.language)
    }

    /// The first `[package]` field or dependency still waiting for its
    /// workspace value, if any, as an error names it.
    ///
    /// Verus has no model of the text.  The loader's
    /// `standalone_package_standard_marker_errors` covers a field, the
    /// CLI's `workspace_inheritance_inside_target_cfg_is_rejected` a
    /// dependency.
    #[must_use]
    pub fn workspace_marker(&self) -> Option<String> {
        if let Some(field) = self.workspace_marker_field() {
            return Some(format!("`{field}`"));
        }
        let Dependency {
            name,
            kind,
            condition,
            ..
        } = workspace_dependency(&self.dependencies)?;
        let table = kind.manifest_table(condition.as_ref());
        Some(format!("`{}` under {table}", name.as_str()))
    }

    /// Record which fields the manifest leaves to the workspace.
    #[must_use]
    pub fn with_inherited(mut self, inherited: InheritedPackageFields) -> Self {
        self.inherited = inherited;
        self
    }

    /// Attach manifest-declared `[profile.*]` definitions to this
    /// package.  Returns the same package so callers can chain it
    /// after [`Package::with_config`] without exploding the
    /// constructor signature for every new optional table.
    #[must_use]
    pub fn with_profiles(mut self, profiles: BTreeMap<ProfileName, ProfileDefinition>) -> Self {
        self.profiles = profiles;
        self
    }
}

/// Bundled inputs for [`Package::with_config`].
///
/// `cabin-manifest` builds this from the parsed `cabin.toml` and hands
/// it to [`Package::with_config`].  Threading inputs through one struct
/// keeps `with_config` callable across the workspace without a fixed
/// positional argument order.
#[derive(Debug, Clone)]
pub struct PackageConfigInput {
    /// `package.name` from the manifest.
    pub name: PackageName,
    /// `package.version` from the manifest.
    pub version: semver::Version,
    /// Parsed `[target.*]` definitions.
    pub targets: Vec<Target>,
    /// Parsed `[dependencies]` / `[dev-dependencies]` /
    /// `[build-dependencies]`.
    pub dependencies: Vec<Dependency>,
    /// Parsed `[features]`.
    pub features: Features,
}

impl Package {
    /// The condition of every `[target.'cfg(...)']` entry of the manifest
    /// that declares something.
    ///
    /// Verus cannot check the chain of iterator adapters;
    /// `packaging_a_manifest_warns_about_a_misspelled_platform_once` covers
    /// `toolchain`, and `a_misspelled_platform_only_adds_a_warning` the rest.
    pub fn conditions(&self) -> impl Iterator<Item = &crate::Condition> {
        let dependencies = self.dependencies.iter();
        let sources = self.targets.iter().flat_map(|t| &t.conditional_sources);
        let defines = self
            .targets
            .iter()
            .flat_map(|t| &t.conditional_interface_defines);
        dependencies
            .filter_map(|dep| dep.condition.as_ref())
            .chain(sources.map(|entry| &entry.condition))
            .chain(defines.map(|entry| &entry.condition))
            .chain(self.build.conditional.iter().map(|entry| &entry.condition))
            .chain(
                self.toolchain
                    .conditional
                    .iter()
                    .map(|entry| &entry.condition),
            )
    }

    /// Attach the manifest-declared `[toolchain]` /
    /// `[target.'cfg(...)'.toolchain]` block.  Workspace loaders
    /// reject these declarations on member / path-dep manifests.  A
    /// registry package keeps them without effect, so read the
    /// workspace's from its root settings.
    #[must_use]
    pub fn with_toolchain(mut self, toolchain: ToolchainSettings) -> Self {
        self.toolchain = toolchain;
        self
    }

    /// Attach the manifest-declared `[profile]` and general or named
    /// `[target.'cfg(...)'.profile...]` blocks.  Per-package by design.
    #[must_use]
    pub fn with_build(mut self, build: ProfileSettings) -> Self {
        self.build = build;
        self
    }

    /// Attach the manifest-declared `[package]`-level language
    /// standard fields.  Per-package by design: registry packages'
    /// standard declarations are honored, unlike their raw flag
    /// escape hatches.
    #[must_use]
    pub fn with_language(mut self, language: LanguageStandardSettings) -> Self {
        self.language = language;
        self
    }

    /// Attach the manifest-declared `[build] compiler-wrapper`.
    /// Workspace loaders treat it as they do the toolchain of
    /// [`Package::with_toolchain`].
    #[must_use]
    pub fn with_compiler_wrapper(mut self, request: Option<CompilerWrapperRequest>) -> Self {
        self.compiler_wrapper = request;
        self
    }

    /// Attach the manifest-declared `[patch]` block.  Workspace
    /// loaders reject these declarations on member / path-dep
    /// manifests so only the entry-point manifest's value
    /// reaches downstream crates.
    #[must_use]
    pub fn with_patches(mut self, patches: PatchManifestSettings) -> Self {
        self.patches = patches;
        self
    }

    /// Attach the manifest-declared `[package.upstream]` provenance.
    #[must_use]
    pub fn with_upstream(mut self, upstream: Option<crate::UpstreamProvenance>) -> Self {
        self.upstream = upstream;
        self
    }

    /// Attach the manifest-declared `[package] license` expression.
    #[must_use]
    pub fn with_license(mut self, license: Option<crate::LicenseExpression>) -> Self {
        self.license = license;
        self
    }

    #[must_use]
    pub fn with_display(mut self, display: crate::PackageDisplay) -> Self {
        self.display = display;
        self
    }

    /// Attach the `[package] include` archive allowlist.
    #[must_use]
    pub fn with_include(mut self, include: Vec<Utf8PathBuf>) -> Self {
        self.include = include;
        self
    }

    fn validate_targets(targets: &[Target]) -> Result<(), ValidationError> {
        // Keyed by lowercase name: two names one letter case apart would
        // share output files and object directories on a case-insensitive
        // filesystem.
        let mut seen: HashMap<String, &str> = HashMap::with_capacity(targets.len());
        for target in targets {
            let name = target.name.as_str();
            if let Some(other) = seen.insert(name.to_ascii_lowercase(), name) {
                return Err(if other == name {
                    ValidationError::DuplicateTargetName(name.to_owned())
                } else {
                    ValidationError::TargetNamesDifferOnlyInCase(other.to_owned(), name.to_owned())
                });
            }
            validate_target_include_dirs(target)?;
            let include_dirs = target.include_dirs.iter().map(|dir| ("include-dirs", dir));
            let paths = include_dirs
                .chain(target.pch.c.iter().map(|header| ("c-pch", header)))
                .chain(target.pch.cxx.iter().map(|header| ("cxx-pch", header)));
            if let Some((key, value)) =
                crate::build_flags::with_control_character(&target.defines, paths)
            {
                return Err(ValidationError::TargetControlCharacter {
                    target: target.name.as_str().to_owned(),
                    key,
                    value: value.to_owned(),
                });
            }
            validate_header_units(target)?;
            // Compared by spelling, not by path components.
            let declared: HashSet<&str> = target
                .declared_sources()
                .map(|source| source.as_str())
                .collect();
            if let Some(path) = target.instruction_sets.keys().find(|path| {
                crate::classify_source(path).is_none() || !declared.contains(path.as_str())
            }) {
                return Err(ValidationError::InstructionSetsForUnknownSource {
                    target: target.name.as_str().to_owned(),
                    path: path.clone(),
                });
            }
            if let Some(path) = target
                .pch
                .headers()
                .find(|header| crate::build_flags::include_dir_escape(header).is_some())
            {
                return Err(ValidationError::PchOutsidePackage {
                    target: target.name.as_str().to_owned(),
                    path: path.clone(),
                });
            }
            if let Some(path) = target.pch.exclude.iter().find(|path| {
                crate::classify_source(path).is_none() || !declared.contains(path.as_str())
            }) {
                return Err(ValidationError::PchExcludeOfUnknownSource {
                    target: target.name.as_str().to_owned(),
                    path: path.clone(),
                });
            }
        }
        let mut claimed: BTreeMap<&str, &str> = BTreeMap::new();
        for target in targets {
            let Some(links) = &target.links else {
                continue;
            };
            validate_links_identity(links)?;
            // Only compiled libraries produce a linkable artifact.
            // Header-only targets emit no symbols of their own, so a
            // claim there would make two wrappers of the same headers
            // falsely conflict; executables have no consumers to
            // collide in.
            if !target.kind.is_linkable() {
                return Err(ValidationError::LinksOnNonLibraryTarget {
                    target: target.name.as_str().to_owned(),
                    kind: target.kind.as_str().to_owned(),
                    links: links.clone(),
                });
            }
            if let Some(first) = claimed.insert(links.as_str(), target.name.as_str()) {
                return Err(ValidationError::DuplicateTargetLinks {
                    links: links.clone(),
                    first: first.to_owned(),
                    second: target.name.as_str().to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Every `required-features` entry must satisfy the feature
    /// identifier grammar and name a feature declared in this
    /// package's `[features]` table.  The reserved `default` key is
    /// not a declared feature, so requiring it is rejected too.
    fn validate_required_features(
        targets: &[Target],
        features: &Features,
    ) -> Result<(), ValidationError> {
        for target in targets {
            for name in &target.required_features {
                crate::config::validate_feature_identifier(name)?;
                if !features.features.contains_key(name) {
                    return Err(ValidationError::UnknownRequiredFeature {
                        target: target.name.as_str().to_owned(),
                        feature: name.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    fn validate_dependencies(deps: &[Dependency]) -> Result<(), ValidationError> {
        let mut seen: HashSet<(DependencyKind, &str)> = HashSet::with_capacity(deps.len());
        for dep in deps {
            if !seen.insert((dep.kind, dep.name.as_str())) {
                return Err(ValidationError::DuplicateDependency {
                    name: dep.name.as_str().to_owned(),
                    kind: dep.kind,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn version() -> semver::Version {
        semver::Version::parse("0.1.0").unwrap()
    }

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    fn tgt(name: &str) -> TargetName {
        TargetName::new(name).unwrap()
    }

    fn target(name: &str, kind: TargetKind, deps: &[&str]) -> Target {
        Target {
            name: tgt(name),
            kind,
            sources: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: deps.iter().map(|d| TargetDep::from(*d)).collect(),
            required_features: Vec::new(),
            language: LanguageStandardSettings::default(),
            links: None,
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: BTreeMap::new(),
            pch: crate::PrecompiledHeaders::default(),
        }
    }

    #[test]
    fn links_identity_grammar_accepts_real_native_names() {
        for good in ["z", "png16", "sqlite3", "stdc++", "gtest_main", "SDL2-2.0"] {
            assert!(
                validate_links_identity(good).is_ok(),
                "expected {good:?} to satisfy the links grammar"
            );
        }
        for bad in ["", " ", "lib z", "z/1", "z:1", "z\u{e9}"] {
            assert_matches!(
                validate_links_identity(bad),
                Err(ValidationError::InvalidLinksValue(_)),
                "expected {bad:?} to be rejected"
            );
        }
    }

    /// The three package-level `links` rules: grammar, library-only
    /// kinds, and per-package claim uniqueness.  Distinct claims on
    /// distinct library targets pass.
    #[test]
    fn package_validates_target_links_claims() {
        let with_links = |name: &str, kind: TargetKind, links: &str| {
            let mut t = target(name, kind, &[]);
            t.links = Some(links.to_owned());
            t
        };
        let ok = Package::new(
            pkg("demo"),
            version(),
            vec![
                with_links("one", TargetKind::Library, "z"),
                with_links("two", TargetKind::SharedLibrary, "png"),
            ],
            Vec::new(),
        );
        assert!(ok.is_ok());

        let dup = Package::new(
            pkg("demo"),
            version(),
            vec![
                with_links("one", TargetKind::Library, "z"),
                with_links("two", TargetKind::Library, "z"),
            ],
            Vec::new(),
        )
        .unwrap_err();
        assert_matches!(
            dup,
            ValidationError::DuplicateTargetLinks { links, first, second }
                if links == "z" && first == "one" && second == "two"
        );

        for kind in [
            TargetKind::Executable,
            TargetKind::Test,
            TargetKind::Example,
            TargetKind::HeaderOnly,
        ] {
            let err = Package::new(
                pkg("demo"),
                version(),
                vec![with_links("app", kind, "z")],
                Vec::new(),
            )
            .unwrap_err();
            assert_matches!(
                &err,
                ValidationError::LinksOnNonLibraryTarget { kind: k, .. }
                    if k == kind.as_str(),
                "expected LinksOnNonLibraryTarget for {kind:?}, got {err:?}"
            );
        }

        let bad_value = Package::new(
            pkg("demo"),
            version(),
            vec![with_links("one", TargetKind::Library, "lib z")],
            Vec::new(),
        )
        .unwrap_err();
        assert_matches!(bad_value, ValidationError::InvalidLinksValue(_));
    }

    #[test]
    fn instruction_sets_must_key_a_c_or_cxx_source() {
        let with_sets = |path: &str| {
            let mut t = target("lib", TargetKind::Library, &[]);
            t.sources = vec!["src/lib.c".into(), "src/start.S".into()];
            t.conditional_sources = vec![ConditionalSources {
                condition: Condition::parse_cfg("cfg(arch = \"x86_64\")").unwrap(),
                sources: vec!["src/lib_avx2.c".into()],
            }];
            t.instruction_sets = BTreeMap::from([(path.into(), vec![InstructionSet::Avx2])]);
            Package::new(pkg("demo"), version(), vec![t], Vec::new())
        };
        assert!(with_sets("src/lib.c").is_ok());
        assert!(with_sets("src/lib_avx2.c").is_ok());
        for path in ["src/missing.c", "src/start.S", "src\\lib.c"] {
            let err = with_sets(path).unwrap_err();
            assert_matches!(
                &err,
                ValidationError::InstructionSetsForUnknownSource { target, path: p }
                    if target == "lib" && p == path,
                "expected InstructionSetsForUnknownSource for {path}, got {err:?}"
            );
        }
    }

    #[test]
    fn sources_for_appends_every_matching_list_in_order() {
        let mut t = target("lib", TargetKind::Library, &[]);
        t.sources = vec!["base.c".into(), "base.cpp".into()];
        for (condition, paths) in [
            (r#"cfg(os = "linux")"#, &["one.cc", "two.c"][..]),
            (r#"cfg(os = "windows")"#, &["skip.c"][..]),
            (r#"cfg(arch = "aarch64")"#, &[][..]),
            (r#"cfg(not(os = "windows"))"#, &["three.S", "one.cc"][..]),
        ] {
            t.conditional_sources.push(ConditionalSources {
                condition: Condition::parse_cfg(condition).unwrap(),
                sources: paths.iter().map(Utf8PathBuf::from).collect(),
            });
        }
        let platform = TargetPlatform {
            os: "linux".into(),
            arch: "aarch64".into(),
            ..TargetPlatform::current()
        };
        let paths: Vec<_> = t.sources_for(&platform).map(|p| p.as_str()).collect();
        assert_eq!(
            paths,
            ["base.c", "base.cpp", "one.cc", "two.c", "three.S", "one.cc"]
        );
    }

    /// The unconditional list, then each matching conditional list in
    /// order, a later entry replacing an earlier one's value for the
    /// same macro.
    #[test]
    fn interface_defines_for_layers_matching_lists_later_wins() {
        let mut t = target("lib", TargetKind::HeaderOnly, &[]);
        t.interface_defines = vec!["API".into(), "LEVEL_MAX=(1<<5)".into(), "LEVEL=1".into()];
        for (condition, defines) in [
            (r#"cfg(os = "windows")"#, ["WIN32", "LEVEL=2"]),
            (r#"cfg(not(os = "linux"))"#, ["LEVEL", "NOT_LINUX"]),
        ] {
            t.conditional_interface_defines
                .push(ConditionalInterfaceDefines {
                    condition: Condition::parse_cfg(condition).unwrap(),
                    defines: defines.map(String::from).to_vec(),
                });
        }
        let on = |os: &str| {
            let platform = TargetPlatform {
                os: os.to_owned(),
                ..TargetPlatform::current()
            };
            t.interface_defines_for(&platform)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(on("linux"), ["API", "LEVEL_MAX=(1<<5)", "LEVEL=1"]);
        assert_eq!(
            on("windows"),
            ["API", "LEVEL_MAX=(1<<5)", "LEVEL", "WIN32", "NOT_LINUX"]
        );
        assert_eq!(
            on("macos"),
            ["API", "LEVEL_MAX=(1<<5)", "LEVEL", "NOT_LINUX"]
        );
    }

    #[test]
    fn package_name_rejects_empty() {
        assert_eq!(
            PackageName::new("").unwrap_err(),
            ValidationError::EmptyPackageName
        );
    }

    #[test]
    fn package_name_rejects_whitespace() {
        let err = PackageName::new("hello world").unwrap_err();
        assert_matches!(err, ValidationError::PackageNameContainsWhitespace(_));
    }

    /// The displayed error must name the grammar so a user reading the
    /// message can fix their manifest without reading the source.
    #[test]
    fn package_name_error_describes_grammar() {
        let displayed = PackageName::new("foo?bar").unwrap_err().to_string();
        assert!(
            displayed.contains("\"foo?bar\""),
            "error must echo the offending name: {displayed}"
        );
        assert!(
            displayed.contains("`[a-z0-9][a-z0-9_-]*`"),
            "error must name the grammar: {displayed}"
        );
        assert!(
            !displayed.contains("did you mean"),
            "no lowercase spelling fixes `?`: {displayed}"
        );
    }

    /// A name that only lowercasing would fix gets that spelling as a
    /// suggestion - never applied.
    #[test]
    fn package_name_error_suggests_the_lowercase_spelling() {
        for (raw, suggestion) in [
            ("Boa", "boa"),
            ("PkgName", "pkgname"),
            ("scope/PKG", "scope/pkg"),
            ("Fmtlib/fmt", "fmtlib/fmt"),
        ] {
            let displayed = PackageName::new(raw).unwrap_err().to_string();
            assert!(
                displayed.contains(&format!("did you mean {suggestion:?}?")),
                "{raw:?} should suggest {suggestion:?}: {displayed}"
            );
        }
        let displayed = PackageName::new("Foo.Bar").unwrap_err().to_string();
        assert!(
            !displayed.contains("did you mean"),
            "lowercasing does not fix `.`: {displayed}"
        );
    }

    #[test]
    fn package_name_accepts_the_canonical_grammar() {
        for raw in [
            "pkg",
            "pkgname",
            "pkg-name",
            "pkg_name",
            "pkg123",
            "9pkg",
            "foo--bar",
            "scope/pkg-name",
            "fmtlib/fmt",
            "a/b",
            "s0me-org/pkg_name",
            "a--b/0_-",
        ] {
            assert!(PackageName::new(raw).is_ok(), "{raw:?} should be accepted");
        }
    }

    #[test]
    fn package_name_rejects_uppercase_dots_and_leading_punctuation() {
        for raw in [
            "PKGNAME",
            "PkgName",
            "pkg.name",
            "foo..bar",
            ".pkg",
            "-pkg",
            "_pkg",
            ".",
            "..",
            "foo\\bar",
            "scope/PKG",
            "scope/pkg.name",
            "scope/_pkg",
        ] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} should be rejected"
            );
        }
        // `../evil` parses as scope `..` + package `evil`; the dot is
        // outside the scope alphabet, so the traversal is rejected as
        // an invalid scope rather than an invalid bare name.
        assert_matches!(
            PackageName::new("../evil").unwrap_err(),
            ValidationError::InvalidPackageScope { .. }
        );
    }

    // -----------------------------------------------------------------
    // Scoped names: `<scope>/<name>` with exactly one `/`.
    // -----------------------------------------------------------------

    #[test]
    fn package_name_rejects_more_than_one_slash() {
        for raw in ["a/b/c", "a//b", "fmtlib/fmt/extra", "a/b/", "fmé/fmt/x"] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::PackageNameTooManySlashes(_),
                "{raw:?} should be rejected: more than one `/`"
            );
        }
    }

    #[test]
    fn package_name_rejects_invalid_scopes() {
        // Uppercase, `_`, `.`, leading/trailing `-`, empty, and
        // over-long scopes are all outside the GitHub-login-compatible
        // scope grammar.
        let too_long = format!("{}/fmt", "a".repeat(40));
        for raw in [
            "Fmtlib/fmt",
            "fmt_lib/fmt",
            "fmé/fmt",
            "fmt.lib/fmt",
            "-fmtlib/fmt",
            "fmtlib-/fmt",
            "/fmt",
            "../fmt",
            too_long.as_str(),
        ] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageScope { .. },
                "{raw:?} should be rejected: invalid scope"
            );
        }
        assert!(PackageName::new(format!("{}/fmt", "a".repeat(39))).is_ok());
    }

    #[test]
    fn package_name_rejects_invalid_scoped_package_part() {
        for raw in ["fmtlib/", "fmtlib/..", "fmtlib/.hidden", "fmtlib/-flag"] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} should be rejected: invalid package part"
            );
        }
    }

    /// The full scoped string must never act as one filesystem path
    /// component: `path_components` is the only sanctioned name-to-path
    /// mapping, and it yields one slash-free, path-safe component per
    /// part.
    #[test]
    fn package_name_path_components_never_yield_a_slash() {
        let scoped = PackageName::new("fmtlib/fmt").unwrap();
        assert!(scoped.is_scoped());
        assert_eq!(scoped.scope(), Some("fmtlib"));
        assert_eq!(scoped.base_name(), "fmt");
        let components: Vec<&str> = scoped.path_components().collect();
        assert_eq!(components, ["fmtlib", "fmt"]);

        let bare = PackageName::new("fmt").unwrap();
        assert!(!bare.is_scoped());
        assert_eq!(bare.scope(), None);
        assert_eq!(bare.base_name(), "fmt");
        let components: Vec<&str> = bare.path_components().collect();
        assert_eq!(components, ["fmt"]);

        for name in ["fmtlib/fmt", "a/b", "plain", "foo-bar"] {
            for component in PackageName::new(name).unwrap().path_components() {
                assert!(
                    is_path_safe_name(component),
                    "component {component:?} of {name:?} must be path-safe"
                );
                assert!(!component.contains('/'));
            }
        }
    }

    /// The scoped form is preserved verbatim through serde: identity is
    /// the full string, with no normalization on either direction.
    #[test]
    fn package_name_scoped_serde_round_trip() {
        let scoped: PackageName = serde_json::from_str("\"fmtlib/fmt\"").unwrap();
        assert_eq!(scoped.as_str(), "fmtlib/fmt");
        assert_eq!(serde_json::to_string(&scoped).unwrap(), "\"fmtlib/fmt\"");
        assert!(serde_json::from_str::<PackageName>("\"a/b/c\"").is_err());
    }

    #[test]
    fn valid_package_scope_grammar() {
        for scope in ["a", "a-b", "a0", "0a", "fmtlib", &"a".repeat(39)] {
            assert!(is_valid_package_scope(scope), "{scope:?} should be valid");
        }
        for scope in ["", "-a", "a-", "A", "a_b", "a.b", &"a".repeat(40)] {
            assert!(
                !is_valid_package_scope(scope),
                "{scope:?} should be invalid"
            );
        }
    }

    /// A leading `-` is rejected so the name cannot be parsed as
    /// a flag when it reaches an argv-driven tool (e.g., the
    /// linker, or `clap` short-option splitting).
    #[test]
    fn package_name_rejects_leading_dash() {
        for raw in ["-foo", "--list-all", "-Lfoo", "-"] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} must be rejected because of the leading `-`"
            );
        }
        // Embedded `-` is still fine.
        assert!(PackageName::new("foo-bar").is_ok());
        assert!(PackageName::new("foo--bar").is_ok());
    }

    #[test]
    fn package_name_rejects_url_reserved() {
        for raw in [
            "foo?bar",
            "foo#bar",
            "foo%2Fbar",
            "foo:bar",
            "foo&bar",
            "foo=bar",
            "foo+bar",
            "foo@bar",
        ] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} should be rejected as URL-reserved / outside grammar"
            );
        }
    }

    #[test]
    fn package_name_rejects_windows_reserved_filename_chars() {
        for raw in [
            "foo<bar", "foo>bar", "foo|bar", "foo\"bar", "foo*bar", "foo:bar",
        ] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} should be rejected as Windows-reserved filename char"
            );
        }
    }

    #[test]
    fn package_name_rejects_non_ascii() {
        // An ASCII-only grammar keeps the encoding in URLs and
        // archive file names unambiguous.
        for raw in ["foo\u{00E9}bar", "\u{4E2D}\u{6587}", "emoji\u{1F600}"] {
            assert_matches!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::InvalidPackageName(_),
                "{raw:?} should be rejected as non-ASCII"
            );
        }
    }

    #[test]
    fn package_name_rejects_control_chars() {
        for raw in ["foo\u{0000}bar", "foo\u{0007}bar", "foo\u{007F}bar"] {
            assert!(PackageName::new(raw).is_err(), "{raw:?} should be rejected");
        }
    }

    #[test]
    fn target_name_rejects_empty() {
        assert_eq!(
            TargetName::new("").unwrap_err(),
            ValidationError::EmptyTargetName
        );
    }

    #[test]
    fn target_name_rejects_whitespace() {
        let err = TargetName::new("a b").unwrap_err();
        assert_matches!(err, ValidationError::TargetNameContainsWhitespace(_));
    }

    /// Symmetric with `package_name_rejects_leading_dash`.  Target
    /// names thread into argv (archiver inputs), where a leading `-`
    /// would be ambiguous with a flag.  The path-safe predicate
    /// rejects it, so the error is `UnsafeTargetName`.
    #[test]
    fn target_name_rejects_leading_dash() {
        for raw in ["-foo", "--release", "-"] {
            assert_matches!(
                TargetName::new(raw).unwrap_err(),
                ValidationError::UnsafeTargetName(_),
                "{raw:?} must be rejected because of the leading `-`"
            );
        }
        // Embedded `-` is still fine.
        assert!(TargetName::new("foo-bar").is_ok());
    }

    /// Target names are joined into object, executable, and library
    /// paths by the build planner.  A manifest like
    /// `[target."/tmp/out"]` would otherwise let an attacker write
    /// build artifacts outside the selected `--build-dir`.  Reject
    /// the full path-component grammar: path separators, parent
    /// references, leading dots, absolute paths, drive letters,
    /// and non-ASCII bytes.
    #[test]
    fn target_name_rejects_path_unsafe_values() {
        for raw in [
            "/foo",
            "foo/bar",
            "\\foo",
            "foo\\bar",
            "..",
            "../evil",
            ".",
            ".hidden",
            "/tmp/out",
            "C:foo",
            "foo\u{00E9}bar",
            "foo\u{0000}bar",
        ] {
            assert_matches!(
                TargetName::new(raw).unwrap_err(),
                ValidationError::UnsafeTargetName(_),
                "{raw:?} should be rejected as path-unsafe"
            );
        }
    }

    #[test]
    fn target_name_accepts_path_safe_values() {
        for raw in [
            "foo", "foo-bar", "foo_bar", "foo.bar", "lib1", "a", "_", "A..Z",
        ] {
            assert!(TargetName::new(raw).is_ok(), "{raw:?} should be accepted");
        }
    }

    #[test]
    fn target_name_rejects_names_windows_reads_as_another() {
        for (raw, reason) in [
            ("foo.", "end with `.`"),
            ("foo.bar.", "end with `.`"),
            ("nul", "device name"),
            ("CON", "device name"),
            ("Prn.txt", "device name"),
            ("aux.tar.gz", "device name"),
            ("com1", "device name"),
            ("LPT9.lib", "device name"),
        ] {
            let err = TargetName::new(raw).unwrap_err();
            assert_matches!(
                &err,
                ValidationError::NonPortableTargetName { name, .. } if name == raw,
                "{raw:?}: {err:?}"
            );
            assert!(err.to_string().contains(reason), "{raw:?}: {err}");
        }
        // Device names only match a whole stem, and Windows has no `COM0`.
        for raw in [
            "Foo",
            "fooBar",
            "foo.bar",
            "con-x",
            "console",
            "nul_check",
            "com10",
            "COM0",
            "lpt0.a",
            "x.nul",
        ] {
            assert!(TargetName::new(raw).is_ok(), "{raw:?} should be accepted");
        }
    }

    #[test]
    fn package_name_rejects_windows_device_names() {
        for (raw, device) in [
            ("con", "con"),
            ("aux", "aux"),
            ("com1", "com1"),
            ("lpt9/fmt", "lpt9"),
            ("fmtlib/nul", "nul"),
        ] {
            assert_eq!(
                PackageName::new(raw).unwrap_err(),
                ValidationError::WindowsDevicePackageName {
                    name: raw.to_owned(),
                    device: device.to_owned()
                }
            );
        }
        for raw in ["con-x", "console", "com0", "lpt0", "com10", "con-x/aux-1"] {
            assert!(PackageName::new(raw).is_ok(), "{raw:?} should be accepted");
        }
    }

    #[test]
    fn project_accepts_valid_targets() {
        let package = Package::new(
            pkg("hello"),
            version(),
            vec![
                target("lib", TargetKind::Library, &[]),
                target("exe", TargetKind::Executable, &["lib"]),
            ],
            Vec::new(),
        )
        .unwrap();
        assert_eq!(package.targets.len(), 2);
        assert!(package.dependencies.is_empty());
    }

    #[test]
    fn project_rejects_duplicate_targets() {
        let err = Package::new(
            pkg("hello"),
            version(),
            vec![
                target("a", TargetKind::Library, &[]),
                target("a", TargetKind::Executable, &[]),
            ],
            Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err, ValidationError::DuplicateTargetName("a".into()));
    }

    #[test]
    fn project_rejects_targets_one_letter_case_apart() {
        let err = Package::new(
            pkg("hello"),
            version(),
            vec![
                target("Tool", TargetKind::Executable, &[]),
                target("lib", TargetKind::Library, &[]),
                target("tool", TargetKind::Library, &[]),
            ],
            Vec::new(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            ValidationError::TargetNamesDifferOnlyInCase("Tool".into(), "tool".into())
        );
    }

    #[test]
    fn project_accepts_unknown_target_dep_for_planner_resolution() {
        // cabin-build resolves target-dep references against the full
        // package graph, so cabin-core accepts unknown names.
        let package = Package::new(
            pkg("hello"),
            version(),
            vec![target("exe", TargetKind::Executable, &["external"])],
            Vec::new(),
        )
        .unwrap();
        assert_eq!(package.targets[0].deps[0], TargetDep::private("external"));
    }

    #[test]
    fn target_dep_serde_round_trips_both_shapes() {
        let private = TargetDep::private("fmt");
        assert_eq!(serde_json::to_string(&private).unwrap(), "\"fmt\"");
        let public = TargetDep {
            reference: "fmt:core".to_owned(),
            public: true,
        };
        assert_eq!(
            serde_json::to_string(&public).unwrap(),
            r#"{"name":"fmt:core","public":true}"#
        );
        for dep in [private, public] {
            let json = serde_json::to_string(&dep).unwrap();
            assert_eq!(serde_json::from_str::<TargetDep>(&json).unwrap(), dep);
        }
    }

    #[test]
    fn project_rejects_required_feature_not_declared() {
        let mut gated = target("tls", TargetKind::Library, &[]);
        gated.required_features = vec!["ssl".into()];
        let err = Package::with_config(PackageConfigInput {
            name: pkg("hello"),
            version: version(),
            targets: vec![gated],
            dependencies: Vec::new(),
            features: Features::default(),
        })
        .unwrap_err();
        assert_eq!(
            err,
            ValidationError::UnknownRequiredFeature {
                target: "tls".into(),
                feature: "ssl".into(),
            }
        );
    }

    #[test]
    fn project_accepts_required_feature_declared_in_features_table() {
        let mut gated = target("tls", TargetKind::Library, &[]);
        gated.required_features = vec!["ssl".into()];
        let features = Features::new(
            Vec::new(),
            [("ssl".to_owned(), Vec::new())].into_iter().collect(),
        )
        .unwrap();
        let package = Package::with_config(PackageConfigInput {
            name: pkg("hello"),
            version: version(),
            targets: vec![gated],
            dependencies: Vec::new(),
            features,
        })
        .unwrap();
        assert_eq!(package.targets[0].required_features, vec!["ssl"]);
    }

    #[test]
    fn project_rejects_required_feature_with_invalid_grammar() {
        // `dep:` / `pkg/feature` entry forms are feature-list
        // syntax, not feature names; `required-features` only
        // accepts local feature identifiers.
        let mut gated = target("tls", TargetKind::Library, &[]);
        gated.required_features = vec!["dep:openssl".into()];
        let err = Package::with_config(PackageConfigInput {
            name: pkg("hello"),
            version: version(),
            targets: vec![gated],
            dependencies: Vec::new(),
            features: Features::default(),
        })
        .unwrap_err();
        assert_eq!(
            err,
            ValidationError::InvalidConfigName {
                kind: "feature",
                value: "dep:openssl".into(),
            }
        );
    }

    #[test]
    fn missing_required_features_reports_unmet_subset_in_order() {
        let mut gated = target("tls", TargetKind::Library, &[]);
        gated.required_features = vec!["ssl".into(), "net".into()];
        assert_eq!(
            gated.missing_required_features(&BTreeSet::new()),
            ["ssl", "net"]
        );
        let enabled: BTreeSet<String> = ["net".to_owned()].into();
        assert_eq!(gated.missing_required_features(&enabled), vec!["ssl"]);
        let both: BTreeSet<String> = ["net".to_owned(), "ssl".to_owned()].into();
        assert!(gated.missing_required_features(&both).is_empty());
    }

    fn dep(name: &str, kind: DependencyKind) -> Dependency {
        Dependency {
            name: pkg(name),
            source: DependencySource::Path(Utf8PathBuf::from("../somewhere")),
            kind,
            optional: false,
            features: Vec::new(),
            default_features: true,
            condition: None,
            ignore_interface_standard: false,
            targets: BTreeSet::new(),
        }
    }

    #[test]
    fn project_rejects_duplicate_dependencies_within_a_kind() {
        let err = Package::new(
            pkg("hello"),
            version(),
            Vec::new(),
            vec![
                dep("greet", DependencyKind::Normal),
                dep("greet", DependencyKind::Normal),
            ],
        )
        .unwrap_err();
        assert_eq!(
            err,
            ValidationError::DuplicateDependency {
                name: "greet".into(),
                kind: DependencyKind::Normal,
            }
        );
    }

    #[test]
    fn project_accepts_same_name_across_different_kinds() {
        // The same package may appear under multiple dependency
        // kind sections - that is the documented duplicate policy.
        let package = Package::new(
            pkg("hello"),
            version(),
            Vec::new(),
            vec![
                dep("fmt", DependencyKind::Normal),
                dep("fmt", DependencyKind::Dev),
            ],
        )
        .expect("same name across distinct kinds is allowed");
        assert_eq!(package.dependencies.len(), 2);
    }

    #[test]
    fn header_only_is_default_buildable_but_produces_nothing() {
        assert!(TargetKind::HeaderOnly.is_default_buildable());
        assert!(TargetKind::HeaderOnly.is_header_only());
        assert!(!TargetKind::HeaderOnly.produces_archive());
        assert!(!TargetKind::HeaderOnly.produces_executable());
    }
}
