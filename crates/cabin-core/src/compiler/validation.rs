//! Backend-compatibility validation for resolved tools.

use std::collections::BTreeSet;

use vstd::prelude::*;

#[cfg(verus_only)]
use super::capabilities::honors_fp_contract_off;
use super::capabilities::{
    c_standard_capability, cxx_standard_capability, fp_contract_off_capability,
    standard_support_detail,
};
use super::identity::{ArchiverKind, CompilerIdentity, CompilerKind, CompilerVersion};
use crate::SourceLanguage;
use crate::language_standard::{CStandard, CxxStandard};

/// Errors produced while validating detected tools against a
/// backend's required capabilities and the requested standards.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub enum ToolDetectionError {
    UnknownCxxRequiresGccStyle {
        spec: String,
    },

    CxxLacksStandard {
        spec: String,
        kind: CompilerKind,
        standard: CxxStandard,
        detail: String,
    },

    UnknownCRequiresGccStyle {
        spec: String,
    },

    CLacksStandard {
        spec: String,
        kind: CompilerKind,
        standard: CStandard,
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
            Self::UnknownCxxRequiresGccStyle { spec } => write!(
                f,
                "selected C++ compiler `{spec}` could not be identified and the current backend requires GCC-style flags"
            ),
            Self::CxxLacksStandard {
                spec,
                kind,
                standard,
                detail,
            } => write!(
                f,
                "selected C++ compiler `{spec}` ({kind}) does not support the requested C++ standard `{standard}`: {detail}"
            ),
            Self::UnknownCRequiresGccStyle { spec } => write!(
                f,
                "selected C compiler `{spec}` could not be identified and the current backend requires GCC-style flags"
            ),
            Self::CLacksStandard {
                spec,
                kind,
                standard,
                detail,
            } => write!(
                f,
                "selected C compiler `{spec}` ({kind}) does not support the requested C standard `{standard}`: {detail}"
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

/// Validate that the resolved C++ compiler can drive one of
/// Cabin's two C++ backends.
///
/// An MSVC-dialect compiler (`cl`, `clang-cl`) drives the `cl.exe`
/// backend; every other recognized compiler drives the GCC/Clang
/// backend.  Detection derives the backend capabilities from the
/// kind alone, so every recognized kind fits one backend and only an
/// unidentified compiler is rejected.  Support for the *requested*
/// language standards is validated separately by
/// [`validate_cxx_standards`] / [`validate_c_standards`].
///
/// # Errors
/// Returns [`ToolDetectionError::UnknownCxxRequiresGccStyle`] for
/// [`CompilerKind::Unknown`].
pub fn validate_cxx_for_backend(
    spec_display: &str,
    kind: CompilerKind,
) -> Result<(), ToolDetectionError> {
    if kind == CompilerKind::Unknown {
        return Err(ToolDetectionError::UnknownCxxRequiresGccStyle {
            spec: spec_display.to_owned(),
        });
    }
    Ok(())
}

/// Validate that the C++ compiler accepts every requested C++
/// standard.  The whole set is checked, not the maximum: MSVC
/// support is non-monotonic (`/std:c++20` exists, `/std:c++11`
/// does not).
///
/// # Errors
/// Returns [`ToolDetectionError::CxxLacksStandard`] for the first
/// unsupported standard, with a version or no-stable-flag detail.
pub fn validate_cxx_standards(
    spec_display: &str,
    identity: &CompilerIdentity,
    requested: &BTreeSet<CxxStandard>,
) -> Result<(), ToolDetectionError> {
    for &standard in requested {
        let capability = cxx_standard_capability(identity, standard);
        if !capability.supported {
            return Err(ToolDetectionError::CxxLacksStandard {
                spec: spec_display.to_owned(),
                kind: identity.kind,
                standard,
                detail: standard_support_detail(capability, identity.kind),
            });
        }
    }
    Ok(())
}

/// C-side twin of [`validate_cxx_standards`].
///
/// # Errors
/// Returns [`ToolDetectionError::CLacksStandard`] for the first
/// unsupported standard, with a version or no-stable-flag detail.
pub fn validate_c_standards(
    spec_display: &str,
    identity: &CompilerIdentity,
    requested: &BTreeSet<CStandard>,
) -> Result<(), ToolDetectionError> {
    for &standard in requested {
        let capability = c_standard_capability(identity, standard);
        if !capability.supported {
            return Err(ToolDetectionError::CLacksStandard {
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

/// C-side twin of [`validate_cxx_for_backend`].
///
/// # Errors
/// Returns [`ToolDetectionError::UnknownCRequiresGccStyle`] for
/// [`CompilerKind::Unknown`].
pub fn validate_cc_for_backend(
    spec_display: &str,
    kind: CompilerKind,
) -> Result<(), ToolDetectionError> {
    if kind == CompilerKind::Unknown {
        return Err(ToolDetectionError::UnknownCRequiresGccStyle {
            spec: spec_display.to_owned(),
        });
    }
    Ok(())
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
