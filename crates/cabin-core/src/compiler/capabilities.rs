//! Capability model and capability derivation from tool identity.

use serde::{Deserialize, Serialize};
use vstd::prelude::*;

use super::identity::{
    ArchiverIdentity, ArchiverKind, CompilerIdentity, CompilerKind, CompilerVersion,
};
use crate::language_standard::{CStandard, CxxStandard};

/// Where one capability decision came from, as `cabin metadata`
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[vstd::prelude::verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub enum CapabilitySource {
    /// Inferred from a recognized compiler kind/version.
    Version,
    /// No recognized kind and version decided the answer: an
    /// `Unknown` tool (unsupported), a recognized compiler whose
    /// version did not parse, for a version-gated capability
    /// (supported: fails open), or `msvc_style_flags` on a GCC/Clang
    /// compiler (unsupported).
    AssumedDefault,
    /// The selected tool is recognizably unable to provide this
    /// capability (e.g.  MSVC asked for GCC-style flags).
    Unsupported,
}

impl CapabilitySource {
    pub fn as_key(self) -> &'static str {
        match self {
            CapabilitySource::Version => "version",
            CapabilitySource::AssumedDefault => "assumed-default",
            CapabilitySource::Unsupported => "unsupported",
        }
    }
}

/// One typed capability decision: whether the tool supports it,
/// and where the answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[vstd::prelude::verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub struct Capability {
    pub supported: bool,
    pub source: CapabilitySource,
}

#[verus_verify]
impl Capability {
    #[verus_spec(capability => ensures capability == (Self { supported: true, source }))]
    pub fn supported_from(source: CapabilitySource) -> Self {
        Self {
            supported: true,
            source,
        }
    }
    #[verus_spec(capability => ensures capability == (Self { supported: false, source }))]
    pub fn unsupported_from(source: CapabilitySource) -> Self {
        Self {
            supported: false,
            source,
        }
    }
}

/// Capability set for a C/C++ compiler.  Every field is decided
/// during detection so the planner can compare its required set
/// against the resolved set without re-running parsing logic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[vstd::prelude::verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub struct CompilerCapabilities {
    /// Accepts GCC-style `-O<n>`, `-DNAME`, `-Idir`, `-c`, `-o`.
    pub gcc_style_flags: Capability,
    /// Accepts MSVC-style `/O<n>`, `/DNAME`, `/I dir`.
    pub msvc_style_flags: Capability,
    /// Accepts `-MD -MF <file>` to write a make-style depfile.
    pub depfile_mmd_mf: Capability,
    /// Can mark dependency include directories as *system* search
    /// paths so diagnostics inside their headers are suppressed.
    /// GCC/Clang spell this `-isystem` (part of the base command
    /// line); `cl` spells it `/external:I` (+ `/external:W0`),
    /// non-experimental from VS2019 16.10 (`cl` 19.29); `clang-cl`
    /// accepts the `/external:` block since clang 13.
    pub external_include_dirs: Capability,
}

/// Capability set for a static-library archiver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[vstd::prelude::verus_verify(external_derive(Serialize), external_derive(Deserialize))]
pub struct ArchiverCapabilities {
    /// Accepts the `crs` mode flags (the planner's archive form).
    pub ar_crs: Capability,
    /// Produces a `.a` static library archive.
    pub static_library_output: Capability,
}

verus! {

/// Whether `version` is `major.minor` or later. One that names no
/// minor version counts as its `.0`.
pub open spec fn at_least(version: CompilerVersion, major: u32, minor: u32) -> bool {
    ||| version.major > major
    ||| version.major == major && version.minor.unwrap_or(0) >= minor
}

/// Whether a compile by `identity` contracts no floating-point
/// operation once a target says `fp-contract = "off"`: only a `cl`
/// known to be older than 19.30 cannot help it.
pub open spec fn honors_fp_contract_off(identity: CompilerIdentity) -> bool {
    identity.kind is Msvc && identity.version is Some ==> at_least(
        identity.version.unwrap(),
        19,
        30,
    )
}

} // verus!

/// Decide a version-gated capability for a recognized compiler whose
/// minimum supporting version is `(min_major, min_minor)`.  A parsed
/// version at or above the threshold is `supported`; below it,
/// `unsupported`.  An unparsed version (`None`) is `supported` as an
/// assumed default - a recognized compiler always reports a version,
/// so a parse miss must not reject an otherwise-modern compiler.
#[verus_spec(capability =>
    ensures
        capability.supported == match version {
            Some(version) => at_least(*version, min_major, min_minor),
            None => true,
        },
        capability.source is AssumedDefault == version is None,
        capability.source is Version == version is Some,
)]
pub(super) fn version_gated_capability(
    version: Option<&CompilerVersion>,
    min_major: u32,
    min_minor: u32,
) -> Capability {
    let Some(version) = version else {
        return Capability::supported_from(CapabilitySource::AssumedDefault);
    };
    let minor = version.minor.unwrap_or(0);
    if version.major > min_major || (version.major == min_major && minor >= min_minor) {
        Capability::supported_from(CapabilitySource::Version)
    } else {
        Capability::unsupported_from(CapabilitySource::Version)
    }
}

/// Derive a [`CompilerCapabilities`] set from the detected
/// identity's kind and, for version-gated capabilities, its version,
/// with conservative defaults for [`CompilerKind::Unknown`].
pub fn derive_cxx_capabilities(identity: &CompilerIdentity) -> CompilerCapabilities {
    let gcc_style = if identity.kind.supports_gcc_style_command_line() {
        Capability::supported_from(CapabilitySource::Version)
    } else if identity.kind.speaks_msvc_dialect() {
        Capability::unsupported_from(CapabilitySource::Unsupported)
    } else {
        Capability::unsupported_from(CapabilitySource::AssumedDefault)
    };
    let msvc_style = if identity.kind.speaks_msvc_dialect() {
        Capability::supported_from(CapabilitySource::Version)
    } else {
        Capability::unsupported_from(CapabilitySource::AssumedDefault)
    };
    let depfile_mmd_mf = if identity.kind.supports_gcc_style_command_line() {
        Capability::supported_from(CapabilitySource::Version)
    } else if identity.kind.speaks_msvc_dialect() {
        // MSVC-dialect compilers discover headers with `/showIncludes`,
        // not a make-style depfile.
        Capability::unsupported_from(CapabilitySource::Unsupported)
    } else {
        Capability::unsupported_from(CapabilitySource::AssumedDefault)
    };
    let external_include_dirs = match identity.kind {
        CompilerKind::Clang | CompilerKind::AppleClang | CompilerKind::Gcc => {
            Capability::supported_from(CapabilitySource::Version)
        }
        CompilerKind::ClangCl => version_gated_capability(identity.version.as_ref(), 13, 0),
        CompilerKind::Msvc => version_gated_capability(identity.version.as_ref(), 19, 29),
        CompilerKind::Unknown => Capability::unsupported_from(CapabilitySource::AssumedDefault),
    };

    CompilerCapabilities {
        gcc_style_flags: gcc_style,
        msvc_style_flags: msvc_style,
        depfile_mmd_mf,
        external_include_dirs,
    }
}

/// Whether `identity` compiles without contracting floating-point
/// operations when a target sets `fp-contract = "off"`.  GCC and the
/// Clangs take a flag for it; `cl` takes none, and its default
/// `/fp:precise` contracts nothing from 19.30 (Visual Studio 2022
/// 17.0) on.  An unparsed version fails open, as for the standards.
#[verus_spec(capability => ensures capability.supported == honors_fp_contract_off(*identity))]
pub(crate) fn fp_contract_off_capability(identity: &CompilerIdentity) -> Capability {
    match identity.kind {
        CompilerKind::Msvc => version_gated_capability(identity.version.as_ref(), 19, 30),
        _ => Capability::supported_from(CapabilitySource::Version),
    }
}

/// Whether `identity` accepts the exact flag spelling for a C
/// `standard` (`-std=<std>` on the GNU dialect, `/std:<std>` on
/// MSVC).  Version thresholds follow the audited table in
/// `docs/language-standards.md`: unknown versions fail open
/// (assumed-default), recognized-but-old versions fail closed, and
/// MSVC-dialect gaps (no stable flag at any version) are
/// `Unsupported`.  Unknown compiler kinds are rejected earlier by
/// the backend validation, so their entry here is conservative.
#[must_use]
pub fn c_standard_capability(identity: &CompilerIdentity, standard: CStandard) -> Capability {
    use CStandard::{C11, C17, C23, C89, C99};
    let version = identity.version.as_ref();
    let always = Capability::supported_from(CapabilitySource::Version);
    let no_flag = Capability::unsupported_from(CapabilitySource::Unsupported);
    match identity.kind {
        CompilerKind::Gcc => match standard {
            C89 | C99 | C11 => always,
            // `-std=c17` spelling: GCC 8; `-std=c23`: GCC 14.
            C17 => version_gated_capability(version, 8, 0),
            C23 => version_gated_capability(version, 14, 0),
        },
        CompilerKind::Clang => match standard {
            C89 | C99 | C11 => always,
            // `-std=c17`: Clang 6; `-std=c23`: Clang 18.
            C17 => version_gated_capability(version, 6, 0),
            C23 => version_gated_capability(version, 18, 0),
        },
        CompilerKind::AppleClang => match standard {
            C89 | C99 | C11 => always,
            // Apple clang 10 (Xcode 10) is LLVM-6-based; Apple
            // clang 17 (Xcode 16.3) is LLVM-19-based (>= 18).
            C17 => version_gated_capability(version, 10, 0),
            C23 => version_gated_capability(version, 17, 0),
        },
        // `clang-cl` gained `/std:c11` / `/std:c17` in Clang 13
        // (LLVM D95575); there is no `/std:` spelling for the rest.
        CompilerKind::ClangCl => match standard {
            C11 | C17 => version_gated_capability(version, 13, 0),
            C89 | C99 | C23 => no_flag,
        },
        // `cl /std:c11` and `/std:c17` arrived together in VS2019
        // 16.8 (`cl` 19.28); C89/C99/C23 have no selection flag.
        CompilerKind::Msvc => match standard {
            C11 | C17 => version_gated_capability(version, 19, 28),
            C89 | C99 | C23 => no_flag,
        },
        CompilerKind::Unknown => Capability::unsupported_from(CapabilitySource::AssumedDefault),
    }
}

/// C++ twin of [`c_standard_capability`].
#[must_use]
#[verus_spec(capability =>
    ensures
        standard is Cxx23 ==> match identity.kind {
            CompilerKind::ClangCl => !capability.supported,
            CompilerKind::Msvc => capability.supported == match identity.version {
                Some(version) => at_least(version, 19, 52),
                None => true,
            },
            _ => true,
        },
)]
pub fn cxx_standard_capability(identity: &CompilerIdentity, standard: CxxStandard) -> Capability {
    use CxxStandard::{Cxx11, Cxx14, Cxx17, Cxx20, Cxx23, Cxx26, Cxx98};
    let version = identity.version.as_ref();
    let always = Capability::supported_from(CapabilitySource::Version);
    let no_flag = Capability::unsupported_from(CapabilitySource::Unsupported);
    match identity.kind {
        CompilerKind::Gcc => match standard {
            Cxx98 | Cxx11 => always,
            // GCC 5 accepts `-std=c++14` and `-std=c++17` (an
            // undocumented alias of `c++1z` until GCC 8 documents
            // it); `-std=c++20`: GCC 10; `-std=c++23`: GCC 11;
            // `-std=c++26`: GCC 14.
            Cxx14 | Cxx17 => version_gated_capability(version, 5, 0),
            Cxx20 => version_gated_capability(version, 10, 0),
            Cxx23 => version_gated_capability(version, 11, 0),
            Cxx26 => version_gated_capability(version, 14, 0),
        },
        CompilerKind::Clang => match standard {
            Cxx98 | Cxx11 | Cxx14 | Cxx17 => always,
            // `-std=c++20` spelling shipped in Clang 10 (the
            // `release/10.x` LangStandards.def already names
            // `c++20`, with `c++2a` as the deprecated alias; Clang
            // 9 only had `c++2a`); `-std=c++23` and `-std=c++26`
            // both landed in Clang 17.
            Cxx20 => version_gated_capability(version, 10, 0),
            Cxx23 | Cxx26 => version_gated_capability(version, 17, 0),
        },
        CompilerKind::AppleClang => match standard {
            Cxx98 | Cxx11 | Cxx14 | Cxx17 => always,
            // Xcode <-> LLVM mapping: every Apple clang 12 is at
            // least LLVM-10-based, and LLVM 10 already spells
            // `-std=c++20`.  Apple clang 16 (Xcode 16) is
            // LLVM-17-based for the c++23 / c++26 spellings.
            Cxx20 => version_gated_capability(version, 12, 0),
            Cxx23 | Cxx26 => version_gated_capability(version, 16, 0),
        },
        CompilerKind::ClangCl => match standard {
            Cxx14 | Cxx17 => always,
            // Conservative: `/std:c++20` is present by Clang 13.
            Cxx20 => version_gated_capability(version, 13, 0),
            // Cabin does not offer C++23 here: Clang 20 and 21 take
            // `/std:c++23preview` but cannot import a named module
            // with it. C++26 only exists as `c++latest`, and the
            // pre-C++14 standards have no `/std:` spelling.
            Cxx98 | Cxx11 | Cxx23 | Cxx26 => no_flag,
        },
        CompilerKind::Msvc => match standard {
            // `/std:c++14` arrived in VS2015 Update 3 (`cl`
            // 19.00.24210), but the gate compares major.minor and
            // earlier 19.00 builds lack `/std:`, so it starts at
            // VS2017 (`cl` 19.10); `/std:c++17` from `cl` 19.11;
            // `/std:c++20` became stable in VS2019 16.11 (`cl` 19.29
            // - 16.10 shares the minor, so this slightly over-accepts
            // it).
            Cxx14 => version_gated_capability(version, 19, 10),
            Cxx17 => version_gated_capability(version, 19, 11),
            Cxx20 => version_gated_capability(version, 19, 29),
            // An older `cl` only warns about `/std:c++23` and then
            // compiles as C++14.
            Cxx23 => version_gated_capability(version, 19, 52),
            // No stable flag: C++98/11 predate `/std:`, and
            // C++26 only exists as `c++latest`.
            Cxx98 | Cxx11 | Cxx26 => no_flag,
        },
        CompilerKind::Unknown => Capability::unsupported_from(CapabilitySource::AssumedDefault),
    }
}

/// Human-readable reason for an unsupported standard capability,
/// used by the validation errors: either the compiler has no stable
/// flag for the standard at any version, or the detected version
/// predates the flag.
#[must_use]
pub fn standard_support_detail(capability: Capability, kind: CompilerKind) -> String {
    match capability.source {
        CapabilitySource::Unsupported => {
            format!("{kind} has no stable flag selecting this standard")
        }
        CapabilitySource::Version | CapabilitySource::AssumedDefault => {
            "the detected compiler version predates support for this standard's flag".to_owned()
        }
    }
}

/// Derive an [`ArchiverCapabilities`] set from the detected
/// identity.
pub fn derive_ar_capabilities(identity: &ArchiverIdentity) -> ArchiverCapabilities {
    let ar_crs = if identity.kind.supports_ar_crs() {
        Capability::supported_from(CapabilitySource::Version)
    } else if identity.kind == ArchiverKind::Lib {
        Capability::unsupported_from(CapabilitySource::Unsupported)
    } else {
        Capability::unsupported_from(CapabilitySource::AssumedDefault)
    };
    let static_library_output = if identity.kind.produces_static_library() {
        Capability::supported_from(CapabilitySource::Version)
    } else {
        Capability::unsupported_from(CapabilitySource::AssumedDefault)
    };
    ArchiverCapabilities {
        ar_crs,
        static_library_output,
    }
}
