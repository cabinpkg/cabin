//! Typed semantic build flags.
//!
//! Build flags compose across these layers, in order:
//!
//! 1. Per-package general `[profile]` flags from the manifest.
//! 2. Per-package matching `[target.'cfg(...)'.profile]` flags.
//! 3. For each profile in the selected root-to-leaf inheritance
//!    chain, workspace-root `[profile.<name>]` flags followed by
//!    matching package
//!    `[target.'cfg(...)'.profile.<name>]` overlays.
//!
//! No built-in layer precedes them: the per-target standard flag comes
//! from [`crate::language_standard`], and `-O0` / `-g` etc. come from
//! the resolved profile.
//!
//! Manifest-declared fields: defines, include directories, C-only
//! compile arguments, C++-only compile arguments, link arguments, link
//! libraries, and frameworks.  The C/C++ argv spaces stay separate all
//! the way to the planner.

use std::collections::BTreeMap;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::condition::Condition;
use crate::profile::{ProfileDefinition, ProfileName, ResolvedProfile};

/// Manifest-shape build-flag declaration.  One per `[profile]` /
/// `[target.'cfg(...)'.profile]` / `[profile.<name>]` table.
///
/// Every field is optional so omission means "no contribution at
/// this layer".  The manifest parser rejects unknown fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub struct ProfileFlags {
    /// Preprocessor macro definitions, one per entry.  Each value
    /// is either `"NAME"` (defines without a value) or
    /// `"NAME=value"` (defines with an explicit value).  Parse time
    /// rejects an empty entry, one with no name (`"=value"`) and one
    /// with a control character; the planner emits `-DNAME` /
    /// `-DNAME=value` directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defines: Vec<String>,
    /// Additional include directories.  Paths are validated at
    /// parse time: absolute paths and any path containing a `..`
    /// component are rejected so include-search can never escape
    /// a published source archive, and so is a control character.
    #[serde(
        default,
        rename = "include-dirs",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Escape-hatch list of arguments appended verbatim to every
    /// **C** compile command this layer applies to.  Use this for
    /// flags that are valid only when compiling C translation
    /// units (e.g. `-std=c99`).  Empty by default.
    #[serde(default, rename = "cflags", skip_serializing_if = "Vec::is_empty")]
    pub cflags: Vec<String>,
    /// Escape-hatch list of arguments appended verbatim to every
    /// **C++** compile command this layer applies to.  Use this
    /// for flags that are valid only when compiling C++
    /// translation units (e.g. `-fno-rtti`, `-std=c++20`).  Empty
    /// by default.
    #[serde(default, rename = "cxxflags", skip_serializing_if = "Vec::is_empty")]
    pub cxxflags: Vec<String>,
    /// Escape-hatch list of arguments appended verbatim to every
    /// link command this layer applies to.
    #[serde(default, rename = "ldflags", skip_serializing_if = "Vec::is_empty")]
    pub ldflags: Vec<String>,
    /// System libraries this package's objects require, as bare
    /// library names (e.g. `"pthread"`, `"dl"`, `"m"`).  Unlike
    /// `ldflags` - which are raw, unvalidated, and applied only to
    /// the declaring package's own link - `link_libs` are validated
    /// safe library names that **propagate** to the final link of
    /// every executable whose link reaches this package, emitted as
    /// `-l<name>` after the archives so GNU `ld`'s
    /// left-to-right resolution finds them.  Because they are
    /// validated (no leading `-`, no path separators, no spaces)
    /// they cannot inject linker flags, so they are kept even for
    /// untrusted (registry) packages.
    #[serde(default, rename = "link-libs", skip_serializing_if = "Vec::is_empty")]
    pub link_libs: Vec<String>,
    /// Apple frameworks this package's objects require, as bare names
    /// (e.g. `"CoreFoundation"`).  Validated like `link_libs` and
    /// propagated the same way, emitted as `-framework <name>`; links
    /// for other platforms ignore them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frameworks: Vec<String>,
    /// Frameworks this package's objects can run without, handled like
    /// `frameworks` but emitted as `-weak_framework <name>`, so that the
    /// program starts where the system does not have them.  One that a
    /// package of the link names in `frameworks` is not weak.
    #[serde(
        default,
        rename = "weak-frameworks",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub weak_frameworks: Vec<String>,
}

#[verus_verify]
impl ProfileFlags {
    #[verus_spec(empty => ensures empty == (
        self.defines@.len() == 0
            && self.include_dirs@.len() == 0
            && self.cflags@.len() == 0
            && self.cxxflags@.len() == 0
            && self.ldflags@.len() == 0
            && self.link_libs@.len() == 0
            && self.frameworks@.len() == 0
            && self.weak_frameworks@.len() == 0
    ))]
    pub fn is_empty(&self) -> bool {
        self.defines.is_empty()
            && self.include_dirs.is_empty()
            && self.cflags.is_empty()
            && self.cxxflags.is_empty()
            && self.ldflags.is_empty()
            && self.link_libs.is_empty()
            && self.frameworks.is_empty()
            && self.weak_frameworks.is_empty()
    }
}

impl ProfileFlags {
    /// Run the validation rules that apply at manifest parse time.
    ///
    /// - Defines must be non-empty and must not start with `=`.
    /// - Include directories must be relative and must not contain
    ///   any `..` component.
    /// - Neither may contain a control character.
    /// - Link libraries and frameworks must be safe bare names (see
    ///   [`is_safe_link_lib`]).
    ///
    /// # Errors
    /// Returns [`BuildFlagsValidationError::EmptyDefine`] for an empty define,
    /// [`BuildFlagsValidationError::DefineMissingName`] for a define starting
    /// with `=`, [`BuildFlagsValidationError::ControlCharacter`] for a control
    /// character, [`BuildFlagsValidationError::InvalidLinkLib`] for a malformed
    /// link-library name, and propagates any error from validating an include
    /// directory (a non-relative directory or one containing a `..` component),
    /// and [`BuildFlagsValidationError::InvalidFramework`] for a malformed
    /// framework name.
    pub fn validate(&self) -> Result<(), BuildFlagsValidationError> {
        for define in &self.defines {
            if define.is_empty() {
                return Err(BuildFlagsValidationError::EmptyDefine);
            }
            if define.starts_with('=') {
                return Err(BuildFlagsValidationError::DefineMissingName {
                    raw: define.clone(),
                });
            }
        }
        for dir in &self.include_dirs {
            validate_include_dir(dir)?;
        }
        let include_dirs = self.include_dirs.iter().map(|dir| ("include-dirs", dir));
        if let Some((key, value)) = with_control_character(&self.defines, include_dirs) {
            return Err(BuildFlagsValidationError::ControlCharacter {
                key,
                value: value.to_owned(),
            });
        }
        if let Some(lib) = unsafe_name(&self.link_libs) {
            return Err(BuildFlagsValidationError::InvalidLinkLib { raw: lib.clone() });
        }
        if let Some(framework) = self.unsafe_framework() {
            return Err(BuildFlagsValidationError::InvalidFramework {
                raw: framework.clone(),
            });
        }
        Ok(())
    }
}

verus! {

/// A name that holds neither a path nor a second argument, and that no
/// linker reads as a flag.
pub open spec fn is_bare_name(name: Seq<char>) -> bool {
    &&& name.len() > 0
    &&& starts_bare_name(name[0])
    &&& forall|i: int| 0 <= i < name.len() ==>
        #[trigger] starts_bare_name(name[i]) || name[i] == '.' || name[i] == '+' || name[i] == '-'
}

pub open spec fn starts_bare_name(c: char) -> bool {
    vstd::std_specs::char::is_ascii_alphanumeric(c) || c == '_'
}

/// Whether `name` is a safe bare library name for a `link-libs`
/// entry.  The grammar is deliberately strict because `link_libs`
/// propagate to consumers' link lines and are kept even for
/// untrusted dependencies: a value that began with `-` or carried
/// a path / whitespace could smuggle a linker flag (`-Wl,...`,
/// `-fuse-ld=...`) or an arbitrary object path onto the link
/// command.  The accepted set - an alphanumeric/underscore first
/// character followed by alphanumerics and `_`, `.`, `+`, `-` -
/// covers real library names like `pthread`, `dl`, `m`, `stdc++`,
/// and `c++` while rejecting everything that could be a flag or a
/// path.
pub fn is_safe_link_lib(name: &str) -> (safe: bool)
    ensures safe == is_bare_name(name@),
{
    let mut first = true;
    for c in chars: name.chars()
        invariant
            chars.seq() == name@,
            first == (chars.index() == 0),
            !first ==> starts_bare_name(name@[0]),
            forall|i: int| 0 <= i < chars.index() ==>
                #[trigger] starts_bare_name(name@[i]) || name@[i] == '.' || name@[i] == '+'
                    || name@[i] == '-',
    {
        let starts = c.is_ascii_alphanumeric() || c == '_';
        assert(starts == starts_bare_name(name@[chars.index()]));
        if !starts && (first || !matches!(c, '.' | '+' | '-')) {
            return false;
        }
        first = false;
    }
    !first
}

/// `found` is the first of `names` that is no bare name, if there is one.
spec fn first_unsafe(names: Seq<String>, found: Option<&String>) -> bool {
    match found {
        Some(name) => exists|i: int| {
            &&& 0 <= i < names.len()
            &&& #[trigger] names[i] == *name
            &&& !is_bare_name(name@)
            &&& forall|j: int| 0 <= j < i ==> is_bare_name(#[trigger] names[j]@)
        },
        None => forall|i: int| 0 <= i < names.len() ==> is_bare_name(#[trigger] names[i]@),
    }
}

#[allow(clippy::manual_find, reason = "the proof needs the invariant over the visited prefix")]
fn unsafe_name(names: &[String]) -> (found: Option<&String>)
    ensures first_unsafe(names@, found),
{
    for name in seen: names
        invariant
            seen.seq().len() == names@.len(),
            forall|i: int| 0 <= i < names@.len() ==> *seen.seq()[i] == names@[i],
            forall|i: int| 0 <= i < seen.index() ==> is_bare_name(#[trigger] names@[i]@),
    {
        if !is_safe_link_lib(name.as_str()) {
            assert(names@[seen.index()] == *name);
            return Some(name);
        }
    }
    None
}

impl ProfileFlags {
    /// The first framework that is no safe bare name, those of
    /// `weak_frameworks` last.
    fn unsafe_framework(&self) -> (found: Option<&String>)
        ensures first_unsafe(self.frameworks@ + self.weak_frameworks@, found),
    {
        proof {
            let (needed, weak) = (self.frameworks@, self.weak_frameworks@);
            let all = needed + weak;
            assert(forall|i: int| 0 <= i < needed.len() ==> #[trigger] needed[i] == all[i]);
            assert(forall|i: int| 0 <= i < weak.len() ==>
                #[trigger] weak[i] == all[needed.len() + i]);
        }
        match unsafe_name(&self.frameworks) {
            None => unsafe_name(&self.weak_frameworks),
            found => found,
        }
    }
}

} // verus!

/// Conditional `[target.'cfg(...)'.profile]` or
/// `[target.'cfg(...)'.profile.<name>]` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalProfileFlags {
    pub condition: Condition,
    /// `None` for a general target profile layer; `Some` for a named
    /// overlay that applies when the selected profile chain contains it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileName>,
    #[serde(flatten, default, skip_serializing_if = "ProfileFlags::is_empty")]
    pub flags: ProfileFlags,
}

/// Per-package build-flags settings.  Holds the unconditional
/// `[profile]` table plus any `[target.'cfg(...)'.profile]`
/// overrides declared in the same manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSettings {
    #[serde(default, skip_serializing_if = "ProfileFlags::is_empty")]
    pub general: ProfileFlags,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional: Vec<ConditionalProfileFlags>,
}

impl ProfileSettings {
    pub fn is_empty(&self) -> bool {
        self.general.is_empty() && self.conditional.is_empty()
    }
}

/// Final, deterministic build-flag set fed to the planner.
///
/// `defines` holds one entry per macro, the highest-precedence
/// layer's, sorted by macro name; every other list keeps
/// declaration order, and `include_dirs`, `link_libs`, `frameworks`,
/// and `weak_frameworks` also drop repeats after the first occurrence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub struct ResolvedProfileFlags {
    pub defines: Vec<String>,
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Language-neutral compile-time escape-hatch arguments.
    /// Applied to every compile command, both C/C++.
    pub extra_compile_args: Vec<String>,
    /// C-only compile-time escape-hatch arguments.  Applied only
    /// when the compile command produces an object from a `.c`
    /// translation unit.
    pub cflags: Vec<String>,
    /// C++-only compile-time escape-hatch arguments.  Applied only
    /// when the compile command produces an object from a C++
    /// translation unit (`.cc` / `.cpp` / `.cxx` / `.c++` /
    /// `.C`).
    pub cxxflags: Vec<String>,
    pub ldflags: Vec<String>,
    /// Validated bare system-library names that propagate to the
    /// link of every executable depending on this package.  The
    /// build planner walks the dependency closure, collects these,
    /// and emits `-l<name>` (after the archives) on the consumer's
    /// link command.
    pub link_libs: Vec<String>,
    /// Validated Apple framework names that propagate like
    /// `link_libs`, emitted as `-framework <name>`.
    pub frameworks: Vec<String>,
    /// Likewise, emitted as `-weak_framework <name>`.
    pub weak_frameworks: Vec<String>,
}

#[verus_verify]
impl ResolvedProfileFlags {
    #[verus_spec(empty => ensures empty == (
        self.defines@.len() == 0
            && self.include_dirs@.len() == 0
            && self.extra_compile_args@.len() == 0
            && self.cflags@.len() == 0
            && self.cxxflags@.len() == 0
            && self.ldflags@.len() == 0
            && self.link_libs@.len() == 0
            && self.frameworks@.len() == 0
            && self.weak_frameworks@.len() == 0
    ))]
    pub fn is_empty(&self) -> bool {
        self.defines.is_empty()
            && self.include_dirs.is_empty()
            && self.extra_compile_args.is_empty()
            && self.cflags.is_empty()
            && self.cxxflags.is_empty()
            && self.ldflags.is_empty()
            && self.link_libs.is_empty()
            && self.frameworks.is_empty()
            && self.weak_frameworks.is_empty()
    }
}

impl ResolvedProfileFlags {
    /// Compact JSON view used by `cabin metadata`.
    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "defines": self.defines,
            "include_dirs": self
                .include_dirs
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>(),
            "extra_compile_args": self.extra_compile_args,
            "cflags": self.cflags,
            "cxxflags": self.cxxflags,
            "ldflags": self.ldflags,
            "link_libs": self.link_libs,
            "frameworks": self.frameworks,
            "weak_frameworks": self.weak_frameworks,
        })
    }
}

/// Resolve build flags by merging package-owned layers and the selected
/// workspace profile chain in documented order.
///
/// `profile` is the resolved selection and `definitions` is the same
/// workspace-root definition map used to resolve it. Passing `None` skips
/// ordinary and named profile-specific layers.
///
/// `ctx` is the platform / feature / detected-compiler context the
/// conditional layer evaluates against - passing the same
/// [`crate::ConditionContext`] inputs Cabin uses elsewhere keeps
/// the cfg semantics consistent with target dependencies.
///
/// `package_trusted` says whether `package` comes from code the
/// user controls - the workspace root, a member, or a `path`
/// dependency.  When it is `false` (a registry / downloaded
/// dependency) the `cflags` / `cxxflags` / `ldflags` arrays that
/// `package` declares for its own sources are dropped from every
/// package-owned layer: those arrays are
/// unvalidated and a `-fplugin=` / `-B<dir>` / `-specs=` /
/// `-Xclang -load` / `-fuse-ld=<path>` entry would make the
/// compiler or linker execute attacker-supplied code at build
/// time. `include_dirs` are validated at parse time (see
/// [`ProfileFlags::validate`]) and each define reaches the compiler as
/// a single `-D` argument, so both are kept regardless of trust.
/// Workspace-root profile definitions are trusted and always apply.
pub fn resolve_build_flags(
    package: &ProfileSettings,
    profile: Option<&ResolvedProfile>,
    definitions: &BTreeMap<ProfileName, ProfileDefinition>,
    ctx: &crate::condition::ConditionContext<'_>,
    package_trusted: bool,
) -> ResolvedProfileFlags {
    let mut out = ResolvedProfileFlags::default();

    apply_layer(&mut out, &package.general, package_trusted);
    for conditional in package
        .conditional
        .iter()
        .filter(|layer| layer.profile.is_none() && layer.condition.evaluate(ctx))
    {
        apply_layer(&mut out, &conditional.flags, package_trusted);
    }
    if let Some(profile) = profile {
        for name in &profile.inherits_chain {
            if let Some(flags) = definitions
                .get(name)
                .and_then(|definition| definition.build.as_ref())
            {
                apply_layer(&mut out, flags, true);
            }
            for conditional in package.conditional.iter().filter(|layer| {
                layer.profile.as_ref() == Some(name) && layer.condition.evaluate(ctx)
            }) {
                apply_layer(&mut out, &conditional.flags, package_trusted);
            }
        }
    }

    finalize(&mut out);
    out
}

verus! {

/// `after` is `before` and then only copies of `items`.
#[verifier::prophetic]
spec fn grown<T: Clone>(before: Seq<T>, items: Seq<T>, after: Seq<T>) -> bool {
    &&& before.is_prefix_of(after)
    &&& forall|i: int| before.len() <= i < after.len() ==>
        exists|j: int| 0 <= j < items.len() && cloned(items[j], #[trigger] after[i])
}

/// Append `items` into `target`, skipping any item already present,
/// so the first occurrence wins and order is preserved.  The contract
/// says only that `target` keeps what it had and gets nothing but
/// copies of `items`; tests check that no item is lost, repeated or
/// moved.
fn extend_dedup_first_occurrence<T: PartialEq + Clone>(target: &mut Vec<T>, items: &[T])
    ensures grown(old(target)@, items@, final(target)@),
{
    for item in items
        invariant grown(old(target)@, items@, target@),
    {
        if !target.contains(item) {
            target.push(item.clone());
        }
    }
}

/// Merge one layer. An untrusted one changes only the five lists that
/// `!trusted` names, so a list of raw flags added to either type stays
/// out until this contract says otherwise. No contract checks `trusted`
/// itself: [`resolve_build_flags`] must pass `false` for every layer that
/// an untrusted package owns.
fn apply_layer(out: &mut ResolvedProfileFlags, layer: &ProfileFlags, trusted: bool)
    ensures
        final(out).defines.deep_view() == old(out).defines.deep_view() + layer.defines.deep_view(),
        grown(old(out).include_dirs@, layer.include_dirs@, final(out).include_dirs@),
        grown(old(out).link_libs@, layer.link_libs@, final(out).link_libs@),
        grown(old(out).frameworks@, layer.frameworks@, final(out).frameworks@),
        grown(old(out).weak_frameworks@, layer.weak_frameworks@, final(out).weak_frameworks@),
        !trusted ==> *final(out) == (ResolvedProfileFlags {
            defines: final(out).defines,
            include_dirs: final(out).include_dirs,
            link_libs: final(out).link_libs,
            frameworks: final(out).frameworks,
            weak_frameworks: final(out).weak_frameworks,
            ..*old(out)
        }),
        trusted ==> {
            &&& final(out).cflags.deep_view() == old(out).cflags.deep_view() + layer.cflags.deep_view()
            &&& final(out).cxxflags.deep_view() == old(out).cxxflags.deep_view() + layer.cxxflags.deep_view()
            &&& final(out).ldflags.deep_view() == old(out).ldflags.deep_view() + layer.ldflags.deep_view()
            &&& final(out).extra_compile_args == old(out).extra_compile_args
        },
{
    // `defines` are appended verbatim here; `finalize` keeps the last
    // entry per macro once at the end.
    out.defines.extend_from_slice(&layer.defines);
    extend_dedup_first_occurrence(&mut out.include_dirs, &layer.include_dirs);
    // `-l` resolution is order-sensitive, so link libraries keep
    // first-occurrence order and drop repeats such as a second `-lm`.
    extend_dedup_first_occurrence(&mut out.link_libs, &layer.link_libs);
    extend_dedup_first_occurrence(&mut out.frameworks, &layer.frameworks);
    extend_dedup_first_occurrence(&mut out.weak_frameworks, &layer.weak_frameworks);
    if trusted {
        out.cflags.extend_from_slice(&layer.cflags);
        out.cxxflags.extend_from_slice(&layer.cxxflags);
        out.ldflags.extend_from_slice(&layer.ldflags);
    }
}

} // verus!

fn finalize(target: &mut ResolvedProfileFlags) {
    // Layers apply in rising precedence, so the last entry for a macro
    // is its effective definition.  Keeping only that entry, keyed by
    // name, emits each macro once (no redefinition warning) in an order
    // independent of declaration order.
    let mut by_name = BTreeMap::new();
    for define in target.defines.drain(..) {
        by_name.insert(macro_name(&define).to_owned(), define);
    }
    target.defines = by_name.into_values().collect();
}

verus! {

pub open spec fn macro_key(define: Seq<char>) -> Seq<char> {
    let bytes = vstd::utf8::encode_utf8(define);
    let first = |c: u8| match bytes.index_of_first(c) {
        Some(i) => i,
        None => bytes.len() as int,
    };
    let eq = first(b'=');
    let paren = first(b'(');
    vstd::utf8::decode_utf8(bytes.take(if eq < paren { eq } else { paren }))
}

/// The macro a `-D` entry defines: everything before its `=`, or
/// before the parameter list of a function-like `NAME(args)=body`.
pub fn macro_name(define: &str) -> (name: &str)
    ensures
        name@ == macro_key(define@),
        name.spec_bytes().is_prefix_of(define.spec_bytes()),
        forall|i: int| 0 <= i < name.spec_bytes().len() ==>
            #[trigger] name.spec_bytes()[i] != b'=' && name.spec_bytes()[i] != b'(',
        name.spec_bytes().len() < define.spec_bytes().len() ==>
            define.spec_bytes()[name.spec_bytes().len() as int] == b'=' ||
            define.spec_bytes()[name.spec_bytes().len() as int] == b'(',
{
    let bytes = define.as_bytes();
    for (i, byte) in iter: bytes.iter().enumerate()
        invariant
            bytes@ == define.spec_bytes(),
            forall|j: int| 0 <= j < iter.index() ==>
                #[trigger] bytes@[j] != b'=' && bytes@[j] != b'(',
    {
        if matches!(*byte, b'=' | b'(') {
            proof {
                vstd::utf8::encode_utf8_valid_utf8(define@);
                vstd::utf8::is_char_boundary_iff_is_leading_byte(bytes@, i as int);
            }
            let name = define.split_at(i).0;
            proof {
                bytes@.index_of_first_ensures(b'=');
                bytes@.index_of_first_ensures(b'(');
                assert(bytes@.contains(*byte));
                vstd::utf8::encode_utf8_decode_utf8(name@);
            }
            return name;
        }
    }
    proof {
        bytes@.index_of_first_ensures(b'=');
        bytes@.index_of_first_ensures(b'(');
        assert(bytes@.take(bytes.len() as int) =~= bytes@);
        vstd::utf8::encode_utf8_decode_utf8(define@);
    }
    define
}

} // verus!

/// Errors produced while validating a manifest-side build-flags
/// declaration.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BuildFlagsValidationError {
    #[error("[profile] declares an empty define entry")]
    EmptyDefine,
    #[error("[profile] define entry {raw:?} is missing a name")]
    DefineMissingName { raw: String },
    #[error(
        "[profile] link library {raw:?} is not a valid library name; use a bare name like \"pthread\" (no leading `-`, path separators, or whitespace)"
    )]
    InvalidLinkLib { raw: String },
    #[error(
        "[profile] framework {raw:?} is not a valid framework name; use a bare name like \"CoreFoundation\" (no leading `-`, path separators, or whitespace)"
    )]
    InvalidFramework { raw: String },
    #[error(
        "[profile] include directory {path:?} must be a relative path; absolute paths are not allowed"
    )]
    AbsoluteIncludeDir { path: String },
    #[error(
        "[profile] include directory {path:?} must not contain `..`; include search paths cannot escape the package root"
    )]
    IncludeDirHasParent { path: String },
    #[error("[profile] `{key}` entry {value:?} contains a control character")]
    ControlCharacter { key: &'static str, value: String },
}

/// The first define or path with a control character, and its key.  These
/// entries of a registry package reach compiler command lines and response
/// files, and how `cl.exe` reads such a character there is not documented.
///
/// Outside Verus: `char::is_control` has no specification.
/// `defines_and_header_paths_take_no_control_character` in `cabin-manifest`
/// covers it.
pub(crate) fn with_control_character<'a>(
    defines: &'a [String],
    paths: impl Iterator<Item = (&'static str, &'a Utf8PathBuf)>,
) -> Option<(&'static str, &'a str)> {
    defines
        .iter()
        .map(|define| ("defines", define.as_str()))
        .chain(paths.map(|(key, path)| (key, path.as_str())))
        .find(|(_, value)| value.contains(char::is_control))
}

/// How an include directory reaches outside the package that declared
/// it.  Every include dir is joined onto a manifest directory, so both
/// shapes land the compiler's search path somewhere the package does
/// not own.
pub(crate) enum IncludeDirEscape {
    Absolute,
    Parent,
}

/// The shape check the `[profile]` layer and `[target.<name>]`
/// validation share; each words its own error.
pub(crate) fn include_dir_escape(dir: &Utf8Path) -> Option<IncludeDirEscape> {
    if dir.is_absolute() {
        return Some(IncludeDirEscape::Absolute);
    }
    dir.components().find_map(|component| match component {
        Utf8Component::ParentDir => Some(IncludeDirEscape::Parent),
        Utf8Component::Prefix(_) | Utf8Component::RootDir => Some(IncludeDirEscape::Absolute),
        Utf8Component::Normal(_) | Utf8Component::CurDir => None,
    })
}

fn validate_include_dir(dir: &Utf8Path) -> Result<(), BuildFlagsValidationError> {
    match include_dir_escape(dir) {
        Some(IncludeDirEscape::Absolute) => Err(BuildFlagsValidationError::AbsoluteIncludeDir {
            path: dir.to_string(),
        }),
        Some(IncludeDirEscape::Parent) => Err(BuildFlagsValidationError::IncludeDirHasParent {
            path: dir.to_string(),
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{CompilerIdentity, CompilerKind, CompilerVersion};
    use crate::condition::{ConditionContext, ConditionKey, TargetPlatform};
    use crate::profile::{
        ProfileDefinition, ProfileName, ProfileSelection, ResolvedProfile, resolve_profile,
    };
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};

    /// Package metadata and `cabin metadata` have these names in public.
    #[test]
    fn weak_frameworks_have_their_public_names() {
        let weak_frameworks = vec!["CoreHaptics".to_owned()];
        let declared = ProfileFlags {
            weak_frameworks: weak_frameworks.clone(),
            ..ProfileFlags::default()
        };
        assert_eq!(
            serde_json::to_value(&declared).unwrap(),
            serde_json::json!({ "weak-frameworks": ["CoreHaptics"] })
        );
        let resolved = ResolvedProfileFlags {
            weak_frameworks,
            ..ResolvedProfileFlags::default()
        };
        assert_eq!(
            resolved.as_json()["weak_frameworks"],
            serde_json::json!(["CoreHaptics"])
        );
    }

    fn host_for(os: &str) -> TargetPlatform {
        let mut p = TargetPlatform::current();
        p.os = os.to_owned();
        p
    }

    fn profile_name(value: &str) -> ProfileName {
        ProfileName::new(value).unwrap()
    }

    fn profile_definition(
        name: &str,
        inherits: Option<&str>,
        ldflags: &[&str],
    ) -> (ProfileName, ProfileDefinition) {
        let name = profile_name(name);
        (
            name.clone(),
            ProfileDefinition {
                name,
                inherits: inherits.map(profile_name),
                debug: None,
                opt_level: None,
                assertions: None,
                build: Some(ProfileFlags {
                    ldflags: ldflags.iter().map(|flag| (*flag).to_owned()).collect(),
                    ..Default::default()
                }),
            },
        )
    }

    fn profile_definitions() -> BTreeMap<ProfileName, ProfileDefinition> {
        BTreeMap::from([
            profile_definition("release", None, &["release"]),
            profile_definition("static", Some("release"), &["static"]),
        ])
    }

    fn selected_profile(
        name: &str,
        definitions: &BTreeMap<ProfileName, ProfileDefinition>,
    ) -> ResolvedProfile {
        resolve_profile(
            &ProfileSelection::from_name(profile_name(name)),
            definitions,
        )
        .unwrap()
    }

    fn os_condition(os: &str) -> Condition {
        Condition::KeyValue {
            key: ConditionKey::Os,
            value: os.to_owned(),
        }
    }

    fn resolve_without_profile(
        package: &ProfileSettings,
        ctx: &ConditionContext<'_>,
        package_trusted: bool,
    ) -> ResolvedProfileFlags {
        resolve_build_flags(package, None, &BTreeMap::new(), ctx, package_trusted)
    }

    #[test]
    fn named_target_profile_layers_interleave_with_profile_chain() {
        let definitions = profile_definitions();
        let selected = selected_profile("static", &definitions);
        let mut settings = ProfileSettings::default();
        settings.general.ldflags = vec!["base".into()];
        settings.conditional = vec![
            ConditionalProfileFlags {
                condition: os_condition("linux"),
                profile: None,
                flags: ProfileFlags {
                    ldflags: vec!["linux-base".into()],
                    ..Default::default()
                },
            },
            ConditionalProfileFlags {
                condition: os_condition("linux"),
                profile: Some(profile_name("release")),
                flags: ProfileFlags {
                    ldflags: vec!["linux-release".into()],
                    ..Default::default()
                },
            },
            ConditionalProfileFlags {
                condition: os_condition("linux"),
                profile: Some(profile_name("static")),
                flags: ProfileFlags {
                    ldflags: vec!["linux-static".into()],
                    ..Default::default()
                },
            },
        ];

        let resolved = resolve_build_flags(
            &settings,
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(
            resolved.ldflags,
            vec![
                "base",
                "linux-base",
                "release",
                "linux-release",
                "static",
                "linux-static",
            ],
        );
    }

    #[test]
    fn named_target_profile_layers_require_profile_and_target_matches() {
        let definitions = profile_definitions();
        let settings = ProfileSettings {
            conditional: vec![
                ConditionalProfileFlags {
                    condition: os_condition("linux"),
                    profile: Some(profile_name("release")),
                    flags: ProfileFlags {
                        ldflags: vec!["linux-release".into()],
                        ..Default::default()
                    },
                },
                ConditionalProfileFlags {
                    condition: os_condition("linux"),
                    profile: Some(profile_name("undeclared")),
                    flags: ProfileFlags {
                        ldflags: vec!["inert".into()],
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };

        let release = selected_profile("release", &definitions);
        let release_linux = resolve_build_flags(
            &settings,
            Some(&release),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(release_linux.ldflags, vec!["release", "linux-release"]);

        let static_profile = selected_profile("static", &definitions);
        let static_linux = resolve_build_flags(
            &settings,
            Some(&static_profile),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(
            static_linux.ldflags,
            vec!["release", "linux-release", "static"],
        );

        let dev = selected_profile("dev", &definitions);
        let dev_linux = resolve_build_flags(
            &settings,
            Some(&dev),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert!(dev_linux.ldflags.is_empty());

        let static_macos = resolve_build_flags(
            &settings,
            Some(&static_profile),
            &definitions,
            &ConditionContext::platform_only(&host_for("macos")),
            true,
        );
        assert_eq!(static_macos.ldflags, vec!["release", "static"]);
    }

    #[test]
    fn matching_named_target_profile_layers_keep_manifest_order() {
        let definitions = profile_definitions();
        let release = selected_profile("release", &definitions);
        let mut host = host_for("linux");
        host.arch = "x86_64".into();
        let settings = ProfileSettings {
            conditional: vec![
                ConditionalProfileFlags {
                    condition: os_condition("linux"),
                    profile: Some(profile_name("release")),
                    flags: ProfileFlags {
                        ldflags: vec!["linux".into()],
                        ..Default::default()
                    },
                },
                ConditionalProfileFlags {
                    condition: Condition::KeyValue {
                        key: ConditionKey::Arch,
                        value: "x86_64".into(),
                    },
                    profile: Some(profile_name("release")),
                    flags: ProfileFlags {
                        ldflags: vec!["x86_64".into()],
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };

        let resolved = resolve_build_flags(
            &settings,
            Some(&release),
            &definitions,
            &ConditionContext::platform_only(&host),
            true,
        );
        assert_eq!(resolved.ldflags, vec!["release", "linux", "x86_64"]);
    }

    #[test]
    fn inherited_profile_flags_survive_a_flagless_leaf() {
        let mut definitions = profile_definitions();
        definitions.get_mut(&profile_name("static")).unwrap().build = None;
        let selected = selected_profile("static", &definitions);
        let resolved = resolve_build_flags(
            &ProfileSettings::default(),
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(resolved.ldflags, vec!["release"]);
    }

    #[test]
    fn include_dirs_keep_first_occurrence_across_profile_chain() {
        let mut definitions = profile_definitions();
        for (name, dirs) in [
            ("release", ["include", "vendor/include"]),
            ("static", ["include", "third_party"]),
        ] {
            definitions.get_mut(&profile_name(name)).unwrap().build = Some(ProfileFlags {
                include_dirs: dirs.into_iter().map(Utf8PathBuf::from).collect(),
                ..Default::default()
            });
        }
        let selected = selected_profile("static", &definitions);
        let resolved = resolve_build_flags(
            &ProfileSettings::default(),
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(
            resolved.include_dirs,
            vec![
                Utf8PathBuf::from("include"),
                Utf8PathBuf::from("vendor/include"),
                Utf8PathBuf::from("third_party"),
            ],
        );
    }

    #[test]
    fn empty_settings_resolve_to_empty_flags() {
        let p = ProfileSettings::default();
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert!(r.is_empty());
    }

    #[test]
    fn defines_merge_dedup_and_sort() {
        let mut p = ProfileSettings::default();
        p.general.defines = vec!["B".into(), "A".into(), "B".into()];
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(r.defines, vec!["A".to_owned(), "B".to_owned()]);
    }

    #[test]
    fn a_later_layer_redefines_a_macro_whatever_its_spelling() {
        let mut definitions = profile_definitions();
        definitions.get_mut(&profile_name("release")).unwrap().build = Some(ProfileFlags {
            defines: vec!["LEVEL=10".into(), "MODE".into(), "OPT=fast".into()],
            ..Default::default()
        });
        let release = selected_profile("release", &definitions);
        let settings = ProfileSettings {
            general: ProfileFlags {
                defines: vec!["LEVEL=2".into(), "MODE=0".into(), "OPT(x)=x".into()],
                ..Default::default()
            },
            conditional: vec![ConditionalProfileFlags {
                condition: os_condition("linux"),
                profile: Some(profile_name("release")),
                flags: ProfileFlags {
                    defines: vec!["OPT=all".into()],
                    ..Default::default()
                },
            }],
        };

        let resolved = resolve_build_flags(
            &settings,
            Some(&release),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(resolved.defines, ["LEVEL=10", "MODE", "OPT=all"]);
    }

    #[test]
    fn include_dirs_keep_first_occurrence_order() {
        let mut p = ProfileSettings::default();
        p.general.include_dirs = vec![
            Utf8PathBuf::from("include"),
            Utf8PathBuf::from("third_party/include"),
            Utf8PathBuf::from("include"),
        ];
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(
            r.include_dirs,
            vec![
                Utf8PathBuf::from("include"),
                Utf8PathBuf::from("third_party/include"),
            ]
        );
    }

    #[test]
    fn matching_conditional_layer_is_applied() {
        let mut p = ProfileSettings::default();
        p.general.defines = vec!["BASE".into()];
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::KeyValue {
                key: ConditionKey::Os,
                value: "linux".into(),
            },
            profile: None,
            flags: ProfileFlags {
                defines: vec!["LINUX_ONLY".into()],
                ..Default::default()
            },
        });
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(r.defines, vec!["BASE".to_owned(), "LINUX_ONLY".to_owned()]);
    }

    #[test]
    fn non_matching_conditional_layer_is_skipped() {
        let mut p = ProfileSettings::default();
        p.general.defines = vec!["BASE".into()];
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::KeyValue {
                key: ConditionKey::Os,
                value: "macos".into(),
            },
            profile: None,
            flags: ProfileFlags {
                defines: vec!["MAC_ONLY".into()],
                ..Default::default()
            },
        });
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(r.defines, vec!["BASE".to_owned()]);
    }

    #[test]
    fn profile_layer_appends_after_target_conditional() {
        let mut p = ProfileSettings::default();
        p.general.cxxflags = vec!["-fPIC".into()];
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::KeyValue {
                key: ConditionKey::Os,
                value: "linux".into(),
            },
            profile: None,
            flags: ProfileFlags {
                cxxflags: vec!["-flto=thin".into()],
                ..Default::default()
            },
        });
        let prof = ProfileFlags {
            cxxflags: vec!["-Wall".into()],
            ..Default::default()
        };
        let release_name = profile_name("release");
        let definitions = BTreeMap::from([(
            release_name.clone(),
            ProfileDefinition {
                name: release_name,
                inherits: None,
                debug: None,
                opt_level: None,
                assertions: None,
                build: Some(prof),
            },
        )]);
        let selected = selected_profile("release", &definitions);
        let r = resolve_build_flags(
            &p,
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(
            r.cxxflags,
            vec![
                "-fPIC".to_owned(),
                "-flto=thin".to_owned(),
                "-Wall".to_owned(),
            ]
        );
    }

    #[test]
    fn untrusted_package_drops_command_flags_but_keeps_defines_and_includes() {
        let mut p = ProfileSettings::default();
        p.general.defines = vec!["DEP_DEFINE".into()];
        p.general.include_dirs = vec![Utf8PathBuf::from("dep/include")];
        p.general.cflags = vec!["-fplugin=evil.so".into()];
        p.general.cxxflags = vec!["-Xclang".into(), "-load".into()];
        p.general.ldflags = vec!["-fuse-ld=/tmp/evil".into()];
        // A matching conditional layer must not be able to sneak flags past
        // the drop either.
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::KeyValue {
                key: ConditionKey::Os,
                value: "linux".into(),
            },
            profile: None,
            flags: ProfileFlags {
                cxxflags: vec!["-B.".into()],
                ldflags: vec!["-specs=evil.specs".into()],
                ..Default::default()
            },
        });

        let untrusted = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            false,
        );
        assert!(
            untrusted.cflags.is_empty(),
            "untrusted cflags must be dropped"
        );
        assert!(
            untrusted.cxxflags.is_empty(),
            "untrusted cxxflags must be dropped"
        );
        assert!(
            untrusted.ldflags.is_empty(),
            "untrusted ldflags must be dropped"
        );
        // Validated, non-injection fields survive so dependencies can still
        // declare their own defines / include search paths.
        assert_eq!(untrusted.defines, vec!["DEP_DEFINE".to_owned()]);
        assert_eq!(
            untrusted.include_dirs,
            vec![Utf8PathBuf::from("dep/include")]
        );

        // The very same settings are kept verbatim for a trusted package.
        let trusted = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert_eq!(trusted.cflags, vec!["-fplugin=evil.so".to_owned()]);
        assert_eq!(
            trusted.cxxflags,
            vec!["-Xclang".to_owned(), "-load".to_owned(), "-B.".to_owned()]
        );
        assert_eq!(
            trusted.ldflags,
            vec![
                "-fuse-ld=/tmp/evil".to_owned(),
                "-specs=evil.specs".to_owned()
            ]
        );
    }

    #[test]
    fn untrusted_package_still_receives_trusted_profile_layer() {
        let mut p = ProfileSettings::default();
        p.general.cxxflags = vec!["-fplugin=evil.so".into()];
        let prof = ProfileFlags {
            cxxflags: vec!["-O2".into()],
            ldflags: vec!["-s".into()],
            ..Default::default()
        };
        let release_name = profile_name("release");
        let definitions = BTreeMap::from([(
            release_name.clone(),
            ProfileDefinition {
                name: release_name,
                inherits: None,
                debug: None,
                opt_level: None,
                assertions: None,
                build: Some(prof),
            },
        )]);
        let selected = selected_profile("release", &definitions);
        let r = resolve_build_flags(
            &p,
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            false,
        );
        // The dependency's own flag is dropped, but the trusted root profile
        // layer is still applied so the dependency builds with the user's
        // selected flags.
        assert_eq!(r.cxxflags, vec!["-O2".to_owned()]);
        assert_eq!(r.ldflags, vec!["-s".to_owned()]);
    }

    #[test]
    fn untrusted_named_overlay_drops_command_flags_but_keeps_safe_fields() {
        let mut package = ProfileSettings::default();
        package.conditional.push(ConditionalProfileFlags {
            condition: os_condition("linux"),
            profile: Some(profile_name("release")),
            flags: ProfileFlags {
                defines: vec!["SAFE_NAMED_OVERLAY".into()],
                cxxflags: vec!["-B.".into()],
                ldflags: vec!["-specs=evil.specs".into()],
                ..Default::default()
            },
        });
        let release_name = profile_name("release");
        let definitions = BTreeMap::from([(
            release_name.clone(),
            ProfileDefinition {
                name: release_name,
                inherits: None,
                debug: None,
                opt_level: None,
                assertions: None,
                build: Some(ProfileFlags {
                    cxxflags: vec!["-O2".into()],
                    ldflags: vec!["-s".into()],
                    ..Default::default()
                }),
            },
        )]);
        let selected = selected_profile("release", &definitions);

        let resolved = resolve_build_flags(
            &package,
            Some(&selected),
            &definitions,
            &ConditionContext::platform_only(&host_for("linux")),
            false,
        );
        assert_eq!(resolved.defines, vec!["SAFE_NAMED_OVERLAY"]);
        assert_eq!(resolved.cxxflags, vec!["-O2"]);
        assert_eq!(resolved.ldflags, vec!["-s"]);
    }

    #[test]
    fn feature_conditional_layer_gated_by_enabled_features() {
        // `[target.'cfg(feature = "single-threaded")'.profile]
        // defines = ["SQLITE_THREADSAFE=0"]` applies iff the feature
        // is enabled - the sqlite threadsafe-toggle wiring.
        let mut p = ProfileSettings::default();
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::Feature("single-threaded".into()),
            profile: None,
            flags: ProfileFlags {
                defines: vec!["SQLITE_THREADSAFE=0".into()],
                ..Default::default()
            },
        });
        let enabled: BTreeSet<String> = BTreeSet::from(["single-threaded".to_owned()]);
        let on = resolve_without_profile(
            &p,
            &ConditionContext::with_features(&host_for("linux"), &enabled),
            true,
        );
        assert_eq!(on.defines, vec!["SQLITE_THREADSAFE=0".to_owned()]);
        let off = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            true,
        );
        assert!(
            off.defines.is_empty(),
            "feature-off must not apply the layer: {:?}",
            off.defines
        );
    }

    #[test]
    fn compiler_conditional_layer_gated_by_detected_identity() {
        let mut p = ProfileSettings::default();
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::parse_inner(r#"all(cxx = "clang", cxx_version = ">=18")"#)
                .unwrap(),
            profile: None,
            flags: ProfileFlags {
                cxxflags: vec!["-stdlib=libc++".into()],
                ..Default::default()
            },
        });
        let host = host_for("linux");
        let clang18 = CompilerIdentity {
            kind: CompilerKind::Clang,
            version: CompilerVersion::parse("18.1.3"),
            target: None,
            raw_version_line: "clang version 18.1.3".into(),
        };
        let gcc13 = CompilerIdentity {
            kind: CompilerKind::Gcc,
            version: CompilerVersion::parse("13.3.0"),
            target: None,
            raw_version_line: "g++ 13.3.0".into(),
        };

        let matching = ConditionContext::platform_only(&host).with_compilers(None, Some(&clang18));
        let on = resolve_without_profile(&p, &matching, true);
        assert_eq!(on.cxxflags, vec!["-stdlib=libc++".to_owned()]);

        let other = ConditionContext::platform_only(&host).with_compilers(None, Some(&gcc13));
        let off = resolve_without_profile(&p, &other, true);
        assert!(off.cxxflags.is_empty());

        // No detection at all (fail-soft commands): the layer stays off.
        let undetected = ConditionContext::platform_only(&host);
        assert!(
            resolve_without_profile(&p, &undetected, true)
                .cxxflags
                .is_empty()
        );
    }

    /// A library or framework counts where it first appears.  A raw flag
    /// can be the argument of the one before it, so each stays in place.
    #[test]
    fn layers_name_libraries_once_and_keep_every_raw_flag() {
        let layer = |values: &[&str]| {
            let values: Vec<String> = values.iter().map(|&value| value.to_owned()).collect();
            ProfileFlags {
                link_libs: values.clone(),
                frameworks: values.clone(),
                weak_frameworks: values.clone(),
                cflags: values.clone(),
                cxxflags: values.clone(),
                ldflags: values,
                ..Default::default()
            }
        };
        let mut p = ProfileSettings {
            general: layer(&["pthread", "m", "m"]),
            ..Default::default()
        };
        p.conditional.push(ConditionalProfileFlags {
            condition: Condition::KeyValue {
                key: ConditionKey::Family,
                value: "unix".into(),
            },
            profile: None,
            flags: layer(&["dl", "m"]),
        });
        let mut host = host_for("linux");
        host.family = "unix".into();
        let r = resolve_without_profile(&p, &ConditionContext::platform_only(&host), true);
        for named in [r.link_libs, r.frameworks, r.weak_frameworks] {
            assert_eq!(named, ["pthread", "m", "dl"]);
        }
        for raw in [r.cflags, r.cxxflags, r.ldflags] {
            assert_eq!(raw, ["pthread", "m", "m", "dl", "m"]);
        }
    }

    #[test]
    fn link_libs_survive_untrusted_packages() {
        let mut p = ProfileSettings::default();
        p.general.link_libs = vec!["pthread".into()];
        p.general.frameworks = vec!["CoreFoundation".into()];
        p.general.weak_frameworks = vec!["CoreHaptics".into()];
        p.general.ldflags = vec!["-fuse-ld=/tmp/evil".into()];
        let r = resolve_without_profile(
            &p,
            &ConditionContext::platform_only(&host_for("linux")),
            false,
        );
        assert_eq!(r.link_libs, vec!["pthread".to_owned()]);
        assert_eq!(r.frameworks, vec!["CoreFoundation".to_owned()]);
        assert_eq!(r.weak_frameworks, vec!["CoreHaptics".to_owned()]);
        assert!(r.ldflags.is_empty(), "untrusted ldflags must be dropped");
    }

    #[test]
    fn is_safe_link_lib_accepts_bare_library_names() {
        for good in ["pthread", "m", "dl", "stdc++", "c++_shared", "libname_v1.2"] {
            assert!(is_safe_link_lib(good), "expected {good:?} to be accepted");
        }
    }

    #[test]
    fn is_safe_link_lib_rejects_flags_paths_and_whitespace() {
        for bad in [
            "",
            "-lm",
            "-Wl,--foo",
            "+atomic",
            ".hidden",
            "../foo",
            "a/b",
            "/abs",
            "has space",
            "tab\tname",
        ] {
            assert!(!is_safe_link_lib(bad), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn validate_rejects_flag_like_link_lib() {
        for bad in ["-lm", "-Wl,--foo", "../escape", "a/b", "has space", ""] {
            let decl = ProfileFlags {
                link_libs: vec![bad.into()],
                ..Default::default()
            };
            assert_matches!(
                decl.validate(),
                Err(BuildFlagsValidationError::InvalidLinkLib { .. }),
                "expected {bad:?} to be rejected"
            );
            for (frameworks, weak_frameworks) in [
                (vec![bad.into()], vec!["Metal".into()]),
                (vec!["Metal".into()], vec![bad.into()]),
            ] {
                let decl = ProfileFlags {
                    frameworks,
                    weak_frameworks,
                    ..Default::default()
                };
                assert_matches!(
                    decl.validate(),
                    Err(BuildFlagsValidationError::InvalidFramework { .. }),
                    "expected framework {bad:?} to be rejected"
                );
            }
        }
    }

    #[test]
    fn validate_accepts_real_link_lib_names() {
        let decl = ProfileFlags {
            link_libs: vec!["pthread".into(), "dl".into(), "m".into(), "stdc++".into()],
            ..Default::default()
        };
        assert!(decl.validate().is_ok());
    }

    #[test]
    fn validate_rejects_absolute_include_dir() {
        let decl = ProfileFlags {
            include_dirs: vec![Utf8PathBuf::from("/etc/include")],
            ..Default::default()
        };
        let err = decl.validate().unwrap_err();
        assert_matches!(err, BuildFlagsValidationError::AbsoluteIncludeDir { .. });
    }

    #[test]
    fn validate_rejects_parent_traversal_include_dir() {
        let decl = ProfileFlags {
            include_dirs: vec![Utf8PathBuf::from("../sneaky")],
            ..Default::default()
        };
        let err = decl.validate().unwrap_err();
        assert_matches!(err, BuildFlagsValidationError::IncludeDirHasParent { .. });
    }

    #[test]
    fn validate_rejects_empty_define() {
        let decl = ProfileFlags {
            defines: vec![String::new()],
            ..Default::default()
        };
        assert_matches!(
            decl.validate().unwrap_err(),
            BuildFlagsValidationError::EmptyDefine
        );
    }

    #[test]
    fn validate_rejects_define_missing_name() {
        let decl = ProfileFlags {
            defines: vec!["=oops".into()],
            ..Default::default()
        };
        assert_matches!(
            decl.validate().unwrap_err(),
            BuildFlagsValidationError::DefineMissingName { .. }
        );
    }
}
