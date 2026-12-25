//! Top-level error display for `cabin`.
//!
//! The dispatcher returns `anyhow::Error`; some leaves wrap a
//! typed [`cabin_diagnostics::miette::Diagnostic`].
//! [`render_error`] peels through the anyhow chain, asks
//! [`crate::diagnostic_registry`] for the deepest typed
//! candidate it can find, and routes the report through
//! [`cabin_diagnostics::render`] so the user sees a stable
//! `error[<code>]: <message>` block plus the `help:` text the
//! domain author attached.  When no typed diagnostic is found,
//! the formatter falls back to anyhow's default `{:#}`
//! rendering via [`write_plain_error`].

use cabin_core::ColorChoice;
use termcolor::WriteColor;

use crate::diagnostic_registry::{DiagnosticCandidate, downcast_diagnostic};

/// Render a top-level error to stderr, honoring the
/// caller-resolved [`ColorChoice`].
pub(crate) fn render_error(error: &anyhow::Error, color: ColorChoice) {
    let mut stderr = crate::term_setup::stderr_stream(color);
    if let Some(candidate) = deepest_diagnostic(error) {
        let _ = candidate.render(error, &mut stderr);
        return;
    }
    let _ = write_plain_error(&mut stderr, &format!("{error:#}"));
}

/// Whether [`render_error`] shows `error` by a typed diagnostic alone,
/// without the context added around it.
pub(crate) fn shows_only_a_diagnostic(error: &anyhow::Error) -> bool {
    matches!(
        deepest_diagnostic(error),
        Some(DiagnosticCandidate::Rich(_))
    )
}

/// The stable code [`render_error`] shows for `error`, if it shows one.
pub(crate) fn error_code(error: &anyhow::Error) -> Option<String> {
    match deepest_diagnostic(error)? {
        DiagnosticCandidate::Rich(diagnostic) => diagnostic.code().map(|code| code.to_string()),
        DiagnosticCandidate::Coded { code } => Some(code.to_owned()),
    }
}

/// The deepest typed diagnostic in `error`'s source chain.  The
/// deepest is the most specific (e.g. `ManifestError::TomlAt` with
/// source-annotated labels rather than the wrapping
/// `WorkspaceError::Manifest`), so the user sees the diagnostic that
/// carries help text and span info.
fn deepest_diagnostic(error: &anyhow::Error) -> Option<DiagnosticCandidate<'_>> {
    error.chain().filter_map(downcast_diagnostic).last()
}

/// Emit a plain `error: <message>` line, painting only the
/// `error:` prefix.  The message is an error chain that may quote
/// untrusted text and credentials, so its control characters are escaped
/// and its credentials hidden.
pub(crate) fn write_plain_error(
    stderr: &mut impl WriteColor,
    message: &str,
) -> std::io::Result<()> {
    let message = cabin_core::escape_control_chars_keeping_lines(
        &cabin_core::hide_credentials_in_message(message),
    );

    if stderr.supports_color() {
        let mut spec = termcolor::ColorSpec::new();
        spec.set_fg(Some(termcolor::Color::Red)).set_bold(true);
        stderr.set_color(&spec)?;
        stderr.write_all(b"error")?;
        stderr.reset()?;
        writeln!(stderr, ": {message}")
    } else {
        writeln!(stderr, "error: {message}")
    }
}

#[cfg(test)]
mod tests {
    use cabin_diagnostics::code;
    use cabin_index_http::upstream::UpstreamFetchError;

    use super::{DiagnosticCandidate, deepest_diagnostic, write_plain_error};

    /// The code of a recipe's failed upstream download, through the
    /// chain the artifact fetch wraps the download error in.
    fn code_of(download: UpstreamFetchError) -> &'static str {
        let error = anyhow::Error::new(cabin_artifact::ArtifactError::UpstreamDownload {
            name: "pkg".to_owned(),
            version: "1.0.0".to_owned(),
            source: Box::new(download),
        })
        .context("failed to fetch the dependencies");
        match deepest_diagnostic(&error) {
            Some(DiagnosticCandidate::Coded { code }) => code,
            _ => panic!("no code for {error:#}"),
        }
    }

    /// Whether a failed download may pass, or the host has no such
    /// archive, shows in its code; other failures keep the artifact's.
    #[test]
    fn an_upstream_download_failure_is_coded_by_its_kind() {
        let url = || "https://upstream.invalid/pkg-1.0.0.tar.gz".to_owned();
        for (download, expected) in [
            (
                UpstreamFetchError::Unavailable {
                    url: url(),
                    status: 503,
                },
                code::ARTIFACT_UPSTREAM_UNREACHABLE,
            ),
            (
                UpstreamFetchError::TimedOut { url: url() },
                code::ARTIFACT_UPSTREAM_UNREACHABLE,
            ),
            (
                UpstreamFetchError::NotFound {
                    url: url(),
                    status: 410,
                },
                code::ARTIFACT_UPSTREAM_NOT_FOUND,
            ),
            (
                UpstreamFetchError::Status {
                    url: url(),
                    status: 403,
                },
                code::ARTIFACT_ERROR,
            ),
        ] {
            assert_eq!(code_of(download), expected);
        }
    }

    #[test]
    fn source_discovery_reports_the_code_and_cause_once() {
        use cabin_source_discovery::SourceDiscoveryError;

        for (error, cause) in [
            (
                SourceDiscoveryError::Walk(std::io::Error::other("unreadable").into()),
                "unreadable",
            ),
            (
                SourceDiscoveryError::ExcludeNotAbsolute {
                    path: "src".to_owned(),
                },
                "exclude path must be absolute: src",
            ),
        ] {
            let error = anyhow::Error::new(error);
            let mut stderr = termcolor::Buffer::no_color();
            deepest_diagnostic(&error)
                .unwrap()
                .render(&error, &mut stderr)
                .unwrap();
            let text = String::from_utf8(stderr.into_inner()).unwrap();
            for once in [
                code::SOURCE_DISCOVERY_ERROR,
                "source discovery failed",
                cause,
            ] {
                assert_eq!(text.matches(once).count(), 1, "{text}");
            }
        }
    }

    #[test]
    fn plain_error_escapes_control_characters_and_hides_credentials() {
        let mut sink = termcolor::Ansi::new(Vec::new());
        write_plain_error(&mut sink, "bad key `\u{1b}]0;title\u{7}` https://u:pw@h").unwrap();
        let written = String::from_utf8(sink.into_inner()).unwrap();
        assert!(
            written.ends_with(": bad key `\\u{1b}]0;title\\u{7}` https://****@h\n"),
            "{written:?}"
        );
    }
}
