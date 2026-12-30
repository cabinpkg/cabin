use crate::error::ManifestError;
use cabin_core::table::Table;
use cabin_core::{Features, PackageName};
use std::collections::BTreeMap;
use vstd::prelude::*;

/// Validate every `[profile.<name>]` table and convert it into a
/// typed [`cabin_core::ProfileDefinition`].
pub(super) fn profiles_from_raw(
    raw: BTreeMap<String, Table<crate::raw::RawProfile>>,
) -> Result<BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition>, ManifestError> {
    let mut out = BTreeMap::new();
    for (name, Table(raw_profile)) in raw {
        let pname = cabin_core::ProfileName::new(name.clone())
            .map_err(ManifestError::InvalidProfileName)?;
        let inherits = raw_profile
            .inherits
            .clone()
            .map(|v| {
                cabin_core::ProfileName::new(v).map_err(|source| {
                    ManifestError::InvalidInheritedProfileName {
                        profile: pname.as_str().to_owned(),
                        source,
                    }
                })
            })
            .transpose()?;
        let build = profile_flags_from_overrides(&raw_profile)?;
        out.insert(
            pname.clone(),
            cabin_core::ProfileDefinition {
                name: pname,
                inherits,
                debug: raw_profile.debug,
                opt_level: raw_profile.opt_level,
                assertions: raw_profile.assertions,
                build,
            },
        );
    }
    Ok(out)
}

/// Convert one `[toolchain]` table into a typed
/// [`cabin_core::ToolchainDecl`].  Unknown keys are rejected at the
/// TOML layer by `deny_unknown_fields` on
/// [`crate::raw::RawToolchain`].
pub(super) fn toolchain_decl_from_raw_ref(
    raw: &crate::raw::RawToolchain,
) -> Result<cabin_core::ToolchainDecl, ManifestError> {
    let cc = raw.cc.as_deref().map(parse_tool_spec).transpose()?;
    let cxx = raw.cxx.as_deref().map(parse_tool_spec).transpose()?;
    let ar = raw.ar.as_deref().map(parse_tool_spec).transpose()?;
    Ok(cabin_core::ToolchainDecl { cc, cxx, ar })
}

/// Refuse a declared path [`cabin_fs::path::refused_project_path`]
/// names, before anything opens it.
pub(super) fn local_path(path: &str) -> Result<(), ManifestError> {
    if cabin_fs::path::refused_project_path(path) {
        return Err(ManifestError::NetworkPath(path.to_owned()));
    }
    Ok(())
}

pub(super) fn parse_tool_spec(raw: &str) -> Result<cabin_core::ToolSpec, ManifestError> {
    local_path(raw.trim())?;
    cabin_core::ToolSpec::parse_non_empty(raw).ok_or(ManifestError::EmptyToolSpec)
}

/// Whether a `[profile.<name>]` table declares a list of flags, be it an
/// empty one.
#[verus_spec(declares => ensures declares == (
    raw.defines.is_some()
        || raw.include_dirs.is_some()
        || raw.cflags.is_some()
        || raw.cxxflags.is_some()
        || raw.ldflags.is_some()
        || raw.link_libs.is_some()
        || raw.frameworks.is_some()
        || raw.weak_frameworks.is_some()
))]
fn declares_flags(raw: &crate::raw::RawProfile) -> bool {
    raw.defines.is_some()
        || raw.include_dirs.is_some()
        || raw.cflags.is_some()
        || raw.cxxflags.is_some()
        || raw.ldflags.is_some()
        || raw.link_libs.is_some()
        || raw.frameworks.is_some()
        || raw.weak_frameworks.is_some()
}

/// Build a per-profile [`cabin_core::ProfileFlags`] from the flag
/// fields declared directly on a `[profile.<name>]` table, or `None`
/// when it declares none.  Undeclared fields become empty lists:
/// `cabin_core::resolve_build_flags` appends declared lists after
/// the inherited layers, so an empty list and an absent field have
/// the same effect.
pub(super) fn profile_flags_from_overrides(
    raw: &crate::raw::RawProfile,
) -> Result<Option<cabin_core::ProfileFlags>, ManifestError> {
    if !declares_flags(raw) {
        return Ok(None);
    }
    let decl = cabin_core::ProfileFlags {
        defines: raw.defines.clone().unwrap_or_default(),
        include_dirs: raw.include_dirs.clone().unwrap_or_default(),
        cflags: raw.cflags.clone().unwrap_or_default(),
        cxxflags: raw.cxxflags.clone().unwrap_or_default(),
        ldflags: raw.ldflags.clone().unwrap_or_default(),
        link_libs: raw.link_libs.clone().unwrap_or_default(),
        frameworks: raw.frameworks.clone().unwrap_or_default(),
        weak_frameworks: raw.weak_frameworks.clone().unwrap_or_default(),
    };
    decl.validate().map_err(ManifestError::InvalidBuildFlags)?;
    Ok(Some(decl))
}

pub(super) fn build_flags_decl_from_raw_ref(
    raw: &crate::raw::RawProfileFlags,
) -> Result<cabin_core::ProfileFlags, ManifestError> {
    let decl = cabin_core::ProfileFlags {
        defines: raw.defines.clone(),
        include_dirs: raw.include_dirs.clone(),
        cflags: raw.cflags.clone(),
        cxxflags: raw.cxxflags.clone(),
        ldflags: raw.ldflags.clone(),
        link_libs: raw.link_libs.clone(),
        frameworks: raw.frameworks.clone(),
        weak_frameworks: raw.weak_frameworks.clone(),
    };
    decl.validate().map_err(ManifestError::InvalidBuildFlags)?;
    Ok(decl)
}

/// Convert a raw `[patch]` table into typed
/// [`cabin_core::PatchManifestSettings`].  The only supported
/// source kind is `path = "..."`; every other key is rejected
/// by `deny_unknown_fields` on [`crate::raw::RawPatch`].
pub(super) fn patch_settings_from_raw(
    raw: BTreeMap<String, Table<crate::raw::RawPatch>>,
) -> Result<cabin_core::PatchManifestSettings, ManifestError> {
    use cabin_core::PatchSource;

    let mut entries = BTreeMap::new();
    for (name, Table(crate::raw::RawPatch { path })) in raw {
        let package = PackageName::new(name).map_err(ManifestError::Validation)?;
        local_path(path.as_deref().unwrap_or_default().trim())?;
        let source = PatchSource::from_path_field(package.as_str(), path).map_err(|source| {
            ManifestError::InvalidPatch {
                package: package.as_str().to_owned(),
                source,
            }
        })?;
        entries.insert(package, source);
    }
    Ok(cabin_core::PatchManifestSettings { entries })
}

pub(super) fn features_from_raw(mut raw: BTreeMap<String, Vec<String>>) -> Features {
    let default = raw
        .remove(cabin_core::DEFAULT_FEATURE_KEY)
        .unwrap_or_default();
    Features {
        default,
        features: raw,
    }
}
