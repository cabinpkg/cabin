//! Backend-compatibility validation for resolved tools.

use vstd::prelude::*;

#[cfg(verus_only)]
use super::capabilities::honors_fp_contract_off;
use super::capabilities::{
    c_standard_capability, cxx_standard_capability, fp_contract_off_capability,
    standard_support_detail,
};
use super::identity::{ArchiverKind, CompilerIdentity, CompilerKind, CompilerVersion};
use crate::SourceLanguage;
use crate::language_standard::LanguageStandard;
use crate::toolchain::ToolKind;

/// Errors produced while validating detected tools against a
/// backend's required capabilities and the requested standards.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum ToolDetectionError {
    UnknownCompiler {
        tool: ToolKind,
        spec: String,
    },

    LacksStandard {
        spec: String,
        kind: CompilerKind,
        standard: LanguageStandard,
        detail: String,
    },

    UnknownArchiverRequiresArCompatible {
        spec: String,
    },

    LacksFpContractOff {
        spec: String,
        kind: CompilerKind,
        language: SourceLanguage,
        version: CompilerVersion,
    },
}

// Written out, since Verus verifies what a derive adds to this type and cannot
// verify what thiserror generates.
impl std::fmt::Display for ToolDetectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownCompiler { tool, spec } => write!(
                f,
                "selected {tool} `{spec}` could not be identified and the current backend requires GCC-style flags",
                tool = tool.human_label()
            ),
            Self::LacksStandard {
                spec,
                kind,
                standard,
                detail,
            } => write!(
                f,
                "selected {language} compiler `{spec}` ({kind}) does not support the requested {language} standard `{standard}`: {detail}",
                language = standard.language().human_label()
            ),
            Self::UnknownArchiverRequiresArCompatible { spec } => write!(
                f,
                "selected archiver `{spec}` could not be identified and the current backend requires `ar crs`-compatible behavior"
            ),
            Self::LacksFpContractOff {
                spec,
                kind,
                language,
                version,
            } => write!(
                f,
                "selected {language} compiler `{spec}` ({kind} {version}) cannot honor `fp-contract = \"off\"`: before version 19.30 (Visual Studio 2022 17.0) its default `/fp:precise` may contract floating-point operations; use version 19.30 or later",
                language = language.human_label()
            ),
        }
    }
}

impl std::error::Error for ToolDetectionError {}

/// Validate that `tool`, the C or the C++ compiler, can drive one of
/// Cabin's two backends.
///
/// An MSVC-dialect compiler (`cl`, `clang-cl`) drives the `cl.exe`
/// backend; every other recognized compiler drives the GCC/Clang
/// backend.  Detection derives the backend capabilities from the
/// kind alone, so every recognized kind fits one backend and only an
/// unidentified compiler is rejected.  Support for the *requested*
/// language standards is validated separately by [`validate_standards`].
///
/// # Errors
/// Returns [`ToolDetectionError::UnknownCompiler`] for
/// [`CompilerKind::Unknown`].
pub fn validate_compiler_for_backend(
    tool: ToolKind,
    spec_display: &str,
    kind: CompilerKind,
) -> Result<(), ToolDetectionError> {
    if kind == CompilerKind::Unknown {
        return Err(ToolDetectionError::UnknownCompiler {
            tool,
            spec: spec_display.to_owned(),
        });
    }
    Ok(())
}

/// Validate that the compiler accepts every requested standard, all of
/// which are of its language.  Each one is checked, not the maximum: MSVC
/// support is non-monotonic (`/std:c++20` exists, `/std:c++11` does not).
///
/// Outside Verus, which has no specification of most of the two capability
/// tables: that every requested standard is checked.
/// `validate_standards_rejects_msvc_too_old_for_std_flags` covers it.
///
/// # Errors
/// Returns [`ToolDetectionError::LacksStandard`] for the first
/// unsupported standard, with a version or no-stable-flag detail.
pub fn validate_standards(
    spec_display: &str,
    identity: &CompilerIdentity,
    requested: impl IntoIterator<Item = LanguageStandard>,
) -> Result<(), ToolDetectionError> {
    for standard in requested {
        let capability = match standard {
            LanguageStandard::C(level) => c_standard_capability(identity, level),
            LanguageStandard::Cxx(level) => cxx_standard_capability(identity, level),
        };
        if !capability.supported {
            return Err(ToolDetectionError::LacksStandard {
                spec: spec_display.to_owned(),
                kind: identity.kind,
                standard,
                detail: standard_support_detail(capability, identity.kind),
            });
        }
    }
    Ok(())
}

/// Validate that the compiler of `language`'s compiles honors
/// `fp-contract = "off"`, when `requested` has the language.  Only `cl`
/// takes no flag for it, and from 19.30 on its default `/fp:precise`
/// contracts nothing.  An unparsed version passes, as it passes the
/// `/std:` checks.
///
/// # Errors
/// Returns [`ToolDetectionError::LacksFpContractOff`] for a `cl` older
/// than 19.30.
#[verus_spec(result =>
    ensures
        result is Err == (requested@.contains(language) && !honors_fp_contract_off(*identity)),
        result matches Err(error) ==> error matches ToolDetectionError::LacksFpContractOff {
            spec, kind, language: refused, ..
        } && spec@ == spec_display@ && kind == identity.kind && refused == language,
)]
pub fn validate_fp_contract_off(
    spec_display: &str,
    identity: &CompilerIdentity,
    language: SourceLanguage,
    requested: &[SourceLanguage],
) -> Result<(), ToolDetectionError> {
    match &identity.version {
        Some(version)
            if requested.contains(&language) && !fp_contract_off_capability(identity).supported =>
        {
            Err(ToolDetectionError::LacksFpContractOff {
                spec: spec_display.to_owned(),
                kind: identity.kind,
                language,
                version: version.clone(),
            })
        }
        _ => Ok(()),
    }
}

/// Validate that the resolved archiver can drive one of Cabin's
/// two static-library backends: `lib.exe` for MSVC
/// (`lib /OUT:<lib> <objs>`), or an `ar`-compatible archiver for
/// GCC/Clang (`ar crs <lib> <objs>`).  Every recognized kind fits
/// one of them.
///
/// # Errors
/// Returns [`ToolDetectionError::UnknownArchiverRequiresArCompatible`]
/// for [`ArchiverKind::Unknown`].
pub fn validate_ar_for_backend(
    spec_display: &str,
    kind: ArchiverKind,
) -> Result<(), ToolDetectionError> {
    if kind == ArchiverKind::Unknown {
        return Err(ToolDetectionError::UnknownArchiverRequiresArCompatible {
            spec: spec_display.to_owned(),
        });
    }
    Ok(())
}
