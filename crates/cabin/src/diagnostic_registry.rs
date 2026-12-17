//! Registry mapping known typed domain errors to the
//! diagnostic-rendering shape they should use.
//!
//! The `cabin` dispatcher returns `anyhow::Error`; the leaves
//! of that chain are typed domain errors (`ManifestError`,
//! `WorkspaceError`, `ConfigError`, …).  Some implement
//! [`cabin_diagnostics::miette::Diagnostic`] and carry rich
//! source-spanned reports;
//! others only need a stable area code so the renderer can wrap
//! them in `error[<code>]: <message>`.
//!
//! [`downcast_diagnostic`] is the lookup: it walks the known
//! typed-error roots and yields a [`DiagnosticCandidate`] when
//! one matches.  Adding a new diagnostic-bearing error type is
//! a one-line edit here, isolated from the top-level
//! orchestration in `lib.rs::run`.
//!
//! [`crate::error_rendering`] renders the deepest candidate in
//! the source chain through [`cabin_diagnostics`].

use termcolor::WriteColor;

/// A diagnostic recovered from one item in the anyhow source
/// chain.
pub(crate) enum DiagnosticCandidate<'a> {
    /// The domain error itself implements `miette::Diagnostic`
    /// and may carry source snippets or variant-specific help.
    Rich(&'a dyn cabin_diagnostics::miette::Diagnostic),
    /// The domain error is typed and user-facing, but only needs
    /// an area-level stable code.  Wrap it so rendering still goes
    /// through `cabin-diagnostics`.
    Coded { code: &'static str },
}

impl DiagnosticCandidate<'_> {
    pub(crate) fn render(
        &self,
        root: &anyhow::Error,
        stderr: &mut dyn WriteColor,
    ) -> std::io::Result<()> {
        match self {
            Self::Rich(diag) => cabin_diagnostics::render(*diag, stderr),
            Self::Coded { code } => {
                let message = format!("{root:#}");
                let diagnostic = cabin_diagnostics::CodedMessage::new(&message, code);
                cabin_diagnostics::render(&diagnostic, stderr)
            }
        }
    }
}

/// Concrete-type probe for one entry of the area-coded table in
/// [`downcast_diagnostic`].
type Probe = fn(&(dyn std::error::Error + 'static)) -> bool;

/// Walk the known typed-error roots and yield a diagnostic
/// candidate when one matches.
pub(crate) fn downcast_diagnostic<'a>(
    err: &'a (dyn std::error::Error + 'static),
) -> Option<DiagnosticCandidate<'a>> {
    use cabin_diagnostics::code;

    // `err` is one chain element with one concrete type, so at
    // most one probe below matches and their order is irrelevant;
    // `render_error` prefers the deepest matching element.
    if let Some(e) = err.downcast_ref::<cabin_manifest::ManifestError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    // Workspace / artifact / package errors box their inner
    // `ManifestError` (the boxed variant keeps the outer error
    // small enough to pass `clippy::result_large_err`); the
    // chain walker would otherwise skip the manifest layer.
    if let Some(e) = err.downcast_ref::<Box<cabin_manifest::ManifestError>>() {
        return Some(DiagnosticCandidate::Rich(e.as_ref()));
    }
    if let Some(e) = err.downcast_ref::<cabin_workspace::WorkspaceError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    if let Some(e) = err.downcast_ref::<cabin_workspace::PatchResolutionError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    if let Some(e) = err.downcast_ref::<cabin_system_deps::PkgConfigError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    if let Some(e) = err.downcast_ref::<cabin_resolver::ResolveError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    // Walk's display already includes its source, so render the diagnostic alone.
    if let Some(e) = err.downcast_ref::<cabin_source_discovery::SourceDiscoveryError>() {
        return Some(DiagnosticCandidate::Rich(e));
    }
    if let Some(e) = err.downcast_ref::<cabin_config::ConfigError>() {
        return Some(DiagnosticCandidate::Coded {
            code: config_error_code(e),
        });
    }
    if let Some(e) = err.downcast_ref::<cabin_artifact::ArtifactError>() {
        let code = match e {
            cabin_artifact::ArtifactError::UpstreamChecksumMismatch { .. } => {
                code::ARTIFACT_UPSTREAM_CHECKSUM_MISMATCH
            }
            _ => code::ARTIFACT_ERROR,
        };
        return Some(DiagnosticCandidate::Coded { code });
    }
    // The download error under an artifact error; any other kind of it
    // leaves that artifact error's code.
    if let Some(e) = err.downcast_ref::<cabin_index_http::upstream::UpstreamFetchError>() {
        return upstream_fetch_code(e).map(|code| DiagnosticCandidate::Coded { code });
    }

    // Everything below only needs an area-level code.
    // `PlannedStandardError::StandardFlagConflict` boxes the typed conflict
    // (keeping the enum small), so its chain element can be the
    // `Box` - both shapes are listed, like the boxed
    // `ManifestError` above.
    let coded: &[(Probe, &'static str)] = &[
        (
            |e| e.is::<cabin_lockfile::LockfileError>(),
            code::LOCKFILE_ERROR,
        ),
        (|e| e.is::<cabin_build::BuildError>(), code::BUILD_ERROR),
        (
            |e| e.is::<cabin_build_script::Error>(),
            code::BUILD_SCRIPT_ERROR,
        ),
        (
            |e| e.is::<cabin_core::StandardFlagConflict>(),
            code::LANGUAGE_STANDARD_FLAG_CONFLICT,
        ),
        (
            |e| e.is::<Box<cabin_core::StandardFlagConflict>>(),
            code::LANGUAGE_STANDARD_FLAG_CONFLICT,
        ),
        (
            |e| e.is::<cabin_package::PackageError>(),
            code::PACKAGE_ERROR,
        ),
        (
            |e| e.is::<cabin_toolchain::ToolchainError>(),
            code::TOOLCHAIN_ERROR,
        ),
        (
            |e| e.is::<cabin_toolchain::ToolchainDetectionFailure>(),
            code::TOOLCHAIN_ERROR,
        ),
        (
            |e| e.is::<cabin_toolchain::RunError>(),
            code::TOOLCHAIN_ERROR,
        ),
        (
            |e| e.is::<cabin_toolchain::CompilerWrapperResolutionError>(),
            code::TOOLCHAIN_ERROR,
        ),
        (|e| e.is::<cabin_vendor::VendorError>(), code::VENDOR_ERROR),
        (|e| e.is::<cabin_index::IndexError>(), code::INDEX_ERROR),
        (
            |e| e.is::<cabin_index_http::IndexHttpError>(),
            code::INDEX_HTTP_ERROR,
        ),
        (
            |e| e.is::<cabin_publish::PublishError>(),
            code::PUBLISH_ERROR,
        ),
        (|e| e.is::<cabin_fmt::FormatError>(), code::FMT_ERROR),
        (|e| e.is::<cabin_tidy::TidyError>(), code::TIDY_ERROR),
        (|e| e.is::<cabin_test::TestRunError>(), code::TEST_ERROR),
        (
            |e| e.is::<cabin_explain::ExplainError>(),
            code::EXPLAIN_ERROR,
        ),
        (|e| e.is::<cabin_ninja::NinjaError>(), code::NINJA_ERROR),
        (
            |e| e.is::<cabin_feature::FeatureResolverError>(),
            code::FEATURE_ERROR,
        ),
    ];
    coded
        .iter()
        .find(|(is_match, _)| is_match(err))
        .map(|&(_, code)| DiagnosticCandidate::Coded { code })
}

/// The code of a failed upstream download that may pass or that the
/// host has no such archive for; `None` keeps the artifact error's.
fn upstream_fetch_code(
    error: &cabin_index_http::upstream::UpstreamFetchError,
) -> Option<&'static str> {
    use cabin_diagnostics::code;
    use cabin_index_http::upstream::UpstreamFetchError;

    if error.is_transient() {
        Some(code::ARTIFACT_UPSTREAM_UNREACHABLE)
    } else if matches!(error, UpstreamFetchError::NotFound { .. }) {
        Some(code::ARTIFACT_UPSTREAM_NOT_FOUND)
    } else {
        None
    }
}

fn config_error_code(error: &cabin_config::ConfigError) -> &'static str {
    use cabin_config::{ConfigError, ConfigParseError};
    use cabin_diagnostics::code;

    match error {
        ConfigError::Parse {
            source: ConfigParseError::InvalidBuildJobs { .. },
            ..
        } => code::CONFIG_INVALID_BUILD_JOBS,
        _ => code::CONFIG_LOAD_FAILED,
    }
}
