//! Where build outputs live under the build directory.  Every command
//! that writes, reads, or removes outputs derives their paths here:
//!
//! ```text
//! <build-dir>/<profile>/                     the build machine's outputs
//! <build-dir>/.targets/<triple>/<profile>/   `--target <triple>` outputs
//! <build-dir>/.cabin-gc/                     usage catalog (crate::gc)
//! <build-dir>/.cabin-build.lock              lock (crate::gc::BuildDirLock)
//! <build-dir>/.cabin-workspace               owner record (crate::owner)
//!
//! <profile-dir>/build.ninja, compile_commands.json, cabin-toolchain.json
//! <profile-dir>/.cabin-build-scripts/<n>/    the `build.ninja` of a step ([`script_step_manifest`])
//! <profile-dir>/.cabin-build.lock            the tree's lock (crate::gc::BuildDirLock)
//! <profile-dir>/.cabin-<digest>              what a flag or a search leads to (crate::graph)
//! <profile-dir>/packages/<pkg>/              the target context's units
//! <profile-dir>/build-machine/packages/<pkg>/   the build context's units
//! <profile-dir>/[build-machine/].std/<digest>/  the context's standard modules
//! .../packages/<pkg>/.build-script/          a build script and what it generates
//! ```
//!
//! Profile names cannot start with `.`, so no profile directory is
//! `.targets` or another internal entry, and a triple only ever names a
//! directory inside `.targets`.  The triple grammar rejects spellings
//! Windows or a case-insensitive filesystem would alias, and profile
//! resolution refuses two profiles that would, so two distinct
//! profiles or triples never share a directory.

use std::path::{Path, PathBuf};

use cabin_core::{Checksum, PackageName, ProfileName, TargetPlatform};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;
#[cfg(verus_only)]
use vstd::utf8::{
    encode_utf8, encode_utf8_concat, encode_utf8_valid_utf8, is_char_boundary_iff_is_leading_byte,
};

/// The build-directory entry holding one directory per `--target` triple.
pub const TARGETS_DIR: &str = ".targets";

/// The directory under a profile directory that holds the build
/// context's units.
#[verus_verify]
pub const BUILD_CONTEXT_DIR: &str = "build-machine";

/// Objects and precompiled headers live here. This can also be a
/// scoped package's name, so package cleanup must check for overlap.
pub const OBJECT_DIR: &str = "obj";

/// The entry of a package's output directory holding what its build
/// script takes part in: the script's own executable, built in the
/// build context, and what the script writes for the package's units of
/// either context.  A target name cannot start with `.`, so no target
/// output is named like it.
pub const BUILD_SCRIPT_DIR: &str = ".build-script";

/// The empty file of a profile directory whose macros a GNU compile
/// takes ahead of everything else (`-imacros`) when it uses no
/// precompiled header of Cabin's.  GCC reads a `.gch` in place of the
/// first file it includes only, so such a compile reads none.  Compiles
/// name it bare, from the profile directory they run in: Clang cannot
/// spell a path that holds `"` there.
#[verus_verify]
pub const EMPTY_HEADER: &str = ".cabin-empty.h";

/// The entry of a package's output directory holding one directory per
/// shared library the package builds, named after the target.  A
/// program finds a shared library by searching directories for its
/// file name, so each such directory holds that one library and no
/// file an earlier build left beside it.  A target name cannot start
/// with `.`.
pub const SHARED_LIBRARY_DIR: &str = ".shared";

/// As [`SHARED_LIBRARY_DIR`], for the plugins the package builds: a
/// directory a program searches for shared libraries holds no plugin.
pub const PLUGIN_DIR: &str = ".plugins";

/// The entry of [`BUILD_SCRIPT_DIR`] a build script writes its outputs
/// to: the generated sources and headers the package's targets take in.
pub const BUILD_SCRIPT_OUT_DIR: &str = "out";

/// The entry of [`BUILD_SCRIPT_DIR`] holding the last successful run's
/// result.  Cabin writes it anew each time the script runs, and never
/// otherwise.
pub const BUILD_SCRIPT_STAMP: &str = "stamp";

/// The directory holding one platform's profile directories:
/// `build_dir` itself for the build machine, `.targets/<triple>` under
/// it for a `--target` build.
pub fn platform_dir(build_dir: &Path, target: Option<&TargetPlatform>) -> PathBuf {
    match target {
        Some(target) => build_dir.join(TARGETS_DIR).join(&target.target),
        None => build_dir.to_path_buf(),
    }
}

/// The directory one profile's build writes for a platform.
pub fn profile_dir(platform_dir: &Path, profile: &ProfileName) -> PathBuf {
    platform_dir.join(profile.as_str())
}

verus! {

/// `arguments` are none, or only the option that names [`EMPTY_HEADER`].
pub open spec fn only_empty_header(arguments: Seq<String>) -> bool {
    arguments.len() == 0 || (arguments.len() == 2 && arguments[0]@ == "-imacros"@
        && arguments[1]@ == EMPTY_HEADER@)
}

/// Whether nothing but Cabin itself put provider arguments on a compile.
pub fn names_only_empty_header(arguments: &[String]) -> (only: bool)
    ensures
        only == only_empty_header(arguments@),
{
    arguments.is_empty() || (arguments.len() == 2 && arguments[0].as_str() == "-imacros"
        && arguments[1].as_str() == EMPTY_HEADER)
}

fn context_dir(build_context: bool) -> (component: &'static str)
    ensures component@ == if build_context { BUILD_CONTEXT_DIR@ } else { ""@ },
{
    if build_context { BUILD_CONTEXT_DIR } else { "" }
}

/// The first `count` digits of `digest`.
pub(crate) fn digits(digest: &Checksum, count: usize) -> (digits: &str)
    requires count < 64,
    ensures
        encode_utf8(digits@) == encode_utf8(digest.spelling()).skip(7).take(count as int),
{
    let hex = digest.hex();
    proof {
        encode_utf8_valid_utf8(hex@);
        is_char_boundary_iff_is_leading_byte(hex.spec_bytes(), count as int);
    }
    hex.split_at(count).0
}

/// The name of a flag stamp, `.cabin-` and 16 digits.  It is short because
/// Ninja limits the length of a path on Windows.
fn flag_stamp_name(digest: &Checksum) -> (name: String)
    ensures
        encode_utf8(name@) == encode_utf8(".cabin-"@) + encode_utf8(digest.spelling()).skip(
            7,
        ).take(16),
{
    let digits = digits(digest, 16);
    let mut name = ".cabin-".to_owned();
    name.push_str(digits);
    proof {
        encode_utf8_concat(".cabin-"@, digits@);
    }
    name
}

} // verus!

/// The two contexts share a profile and may append their plans.
/// Only the digest of the configured toolchain names the provider.
pub(crate) fn std_module_object(
    profile_dir: &Utf8Path,
    build_context: bool,
    dialect: cabin_driver::Dialect,
    identity: &Checksum,
    module: &str,
) -> Utf8PathBuf {
    profile_dir
        .join(context_dir(build_context))
        .join(".std")
        .join(identity.hex())
        .join(format!("{module}.{}", dialect.object_extension()))
}

/// The stamp of a name that flags give, or of directories that a compile
/// searches, by their `digest` ([`crate::BuildGraph::flag_stamps`]).
pub(crate) fn flag_stamp(profile_dir: &Utf8Path, digest: &Checksum) -> Utf8PathBuf {
    profile_dir.join(flag_stamp_name(digest))
}

/// One package's output directory in a profile directory, in the target
/// context or the build context.  A scoped package nests as
/// `packages/<scope>/<name>`; the full name is never one path component.
pub fn package_dir(profile_dir: &Path, build_context: bool, package: &PackageName) -> PathBuf {
    package.path_components().fold(
        packages_dir(profile_dir, build_context),
        |dir, component| dir.join(component),
    )
}

/// The directory of a profile directory that holds one context's
/// packages.
pub fn packages_dir(profile_dir: &Path, build_context: bool) -> PathBuf {
    profile_dir
        .join(context_dir(build_context))
        .join("packages")
}

/// The Ninja file, below a profile directory, of the `step`th run that
/// builds build scripts.  An archive of a package leaves out every file
/// of this name, and [`previous_target_tree`] looks for one only one
/// level into the directory.
pub fn script_step_manifest(step: usize) -> String {
    format!(".cabin-build-scripts/{step}/build.ninja")
}

/// A directory below `profile_dir` holding a `build.ninja` of its own,
/// when there is one: `profile_dir` is then not a profile's tree but a
/// `--target` triple's from before `.targets`, when a cross build wrote
/// `<build-dir>/<triple>/<profile>/`.  Nothing Cabin writes now puts a
/// `build.ninja` one level into a profile directory.
pub fn previous_target_tree(profile_dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(profile_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|dir| dir.join("build.ninja").is_file())
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_builds_live_apart_from_every_profile() {
        let build = Path::new("build");
        let triple = TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
        // A profile may be named like a triple; its tree still differs.
        let profile = ProfileName::new("x86_64-unknown-linux-gnu".to_owned()).unwrap();
        let native = profile_dir(&platform_dir(build, None), &profile);
        let cross = profile_dir(&platform_dir(build, Some(&triple)), &profile);
        assert_eq!(native, Path::new("build/x86_64-unknown-linux-gnu"));
        assert_eq!(
            cross,
            Path::new("build/.targets/x86_64-unknown-linux-gnu/x86_64-unknown-linux-gnu")
        );
        assert!(!cross.starts_with(&native) && !native.starts_with(&cross));
    }

    #[test]
    fn a_profile_tree_is_told_from_a_previous_target_tree() {
        let dir = assert_fs::TempDir::new().unwrap();
        let profile = dir.path().join("x86_64-unknown-linux-gnu");
        std::fs::create_dir_all(profile.join("packages/app")).unwrap();
        std::fs::create_dir_all(profile.join(BUILD_CONTEXT_DIR)).unwrap();
        std::fs::write(profile.join("build.ninja"), "").unwrap();
        assert_eq!(previous_target_tree(&profile), None);

        std::fs::create_dir_all(profile.join("dev")).unwrap();
        std::fs::write(profile.join("dev/build.ninja"), "").unwrap();
        assert_eq!(previous_target_tree(&profile), Some(profile.join("dev")));
        assert_eq!(previous_target_tree(&dir.path().join("missing")), None);
    }
}
