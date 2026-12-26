//! User-facing diagnostic presentation for Cabin's typed
//! domain errors.
//!
//! Domain crates return typed `thiserror` enums;
//! `cabin-diagnostics` is the single home for their
//! presentation contract:
//!
//! - **Stable codes.** Diagnostic codes
//!   (`cabin::workspace::manifest_not_found`,
//!   `cabin::config::load_failed`, …) are stable across releases.
//!   [`code`] exposes stable string constants for matching them.
//! - **Rendering.** [`render`] walks a [`miette::Diagnostic`]
//!   and emits the report through miette's `fancy`
//!   `GraphicalReportHandler`: source-spanned diagnostics get
//!   the box-drawing snippet view, spanless diagnostics a
//!   `× <message>` header with attached code, help, and
//!   related entries.
//!
//! Crate boundaries:
//!
//! - rendering routes through one of two entry points:
//!   `render_to_string` always emits the no-color theme (used
//!   by tests so output stays byte-stable across terminals);
//!   [`render`] picks the colored or no-color theme from the
//!   writer's own [`WriteColor::supports_color`] report, hides
//!   credentials, and escapes terminal control characters quoted
//!   from untrusted text (manifests, config files, registry
//!   responses).

use std::io;

use miette::{
    GraphicalReportHandler, GraphicalTheme, MietteError, MietteSpanContents, SourceCode,
    SourceSpan, SpanContents,
};
use termcolor::WriteColor;
use vstd::prelude::*;

pub use miette;

/// Stable diagnostic code constants.
///
/// Codes look like `cabin::<area>::<symbol>`.  They are
/// embedded in error reports for users and tooling to match
/// on.  The CLI can attach a constant through [`CodedMessage`].
/// A typed error deriving [`miette::Diagnostic`] also spells
/// out the code in `#[diagnostic(code(...))]`, which takes a
/// bareword path and cannot reference a constant.
pub mod code {
    /// Fallback for config discovery, read, parse, and validation
    /// failures.
    pub const CONFIG_LOAD_FAILED: &str = "cabin::config::load_failed";
    /// `build.jobs` carried zero, a negative value, or a
    /// non-integer value.
    pub const CONFIG_INVALID_BUILD_JOBS: &str = "cabin::config::invalid_build_jobs";
    /// Fallback for `cabin.lock` read, parse, validation, or
    /// write failures.
    pub const LOCKFILE_ERROR: &str = "cabin::lockfile::error";
    /// Dependency resolution could not produce a valid package
    /// set.
    pub const RESOLVER_ERROR: &str = "cabin::resolver::error";
    /// Artifact fetch, verification, or extraction failed.
    pub const ARTIFACT_ERROR: &str = "cabin::artifact::error";
    /// A recipe's upstream archive could not be downloaded for a
    /// reason that may pass, the network or the host, after any
    /// retries.
    pub const ARTIFACT_UPSTREAM_UNREACHABLE: &str = "cabin::artifact::upstream_unreachable";
    /// The host of a recipe's upstream archive answered that it has no
    /// such file (`404` or `410`).
    pub const ARTIFACT_UPSTREAM_NOT_FOUND: &str = "cabin::artifact::upstream_not_found";
    /// A recipe's upstream archive does not hash to the checksum its
    /// recipe pins.
    pub const ARTIFACT_UPSTREAM_CHECKSUM_MISMATCH: &str =
        "cabin::artifact::upstream_checksum_mismatch";
    /// Build graph planning or validation failed.
    pub const BUILD_ERROR: &str = "cabin::build::error";
    /// A package's build script could not be found, confined, or
    /// run, failed, or reported what Cabin refuses.
    pub const BUILD_SCRIPT_ERROR: &str = "cabin::build_script::error";
    /// A package declares a first-class `c-standard` /
    /// `cxx-standard` while its manifest-derived `cflags` /
    /// `cxxflags` also pin one via `-std=` / `/std:`.
    pub const LANGUAGE_STANDARD_FLAG_CONFLICT: &str = "cabin::language::standard_flag_conflict";
    /// Post-resolution standard-compatibility check: a resolved
    /// dependency edge violates the standard-compatibility rules
    /// of `docs/language-standards.md` for a
    /// language the consuming target compiles.  Fails the command
    /// unless the edge carries a per-edge
    /// `ignore-interface-standard = true` override, which instead
    /// emits the sibling unchecked-edge note below.
    pub const LANGUAGE_STANDARD_COMPAT_VIOLATION: &str =
        "cabin::language::standard_compat_violation";
    /// Note: a violated dependency edge was exempted from the
    /// check by `ignore-interface-standard = true` on the
    /// consuming package's `[dependencies]` entry, so it goes
    /// unchecked.
    pub const LANGUAGE_STANDARD_COMPAT_UNCHECKED_EDGE: &str =
        "cabin::language::standard_compat_unchecked_edge";
    /// Package validation, archive creation, or metadata
    /// rendering failed.
    pub const PACKAGE_ERROR: &str = "cabin::package::error";
    /// Local toolchain resolution, detection, or wrapper
    /// resolution failed.
    pub const TOOLCHAIN_ERROR: &str = "cabin::toolchain::error";
    /// Vendor plan construction or materialization failed.
    pub const VENDOR_ERROR: &str = "cabin::vendor::error";
    /// Index discovery or read failed.
    pub const INDEX_ERROR: &str = "cabin::index::error";
    /// Registry index HTTP transport failure.
    pub const INDEX_HTTP_ERROR: &str = "cabin::index_http::error";
    /// `cabin publish` packaging or upload failure.
    pub const PUBLISH_ERROR: &str = "cabin::publish::error";
    /// `cabin fmt` (clang-format invocation) failed.
    pub const FMT_ERROR: &str = "cabin::fmt::error";
    /// `cabin tidy` (clang-tidy invocation) failed.
    pub const TIDY_ERROR: &str = "cabin::tidy::error";
    /// Recursive source discovery (glob / walk) failed.
    pub const SOURCE_DISCOVERY_ERROR: &str = "cabin::source_discovery::error";
    /// `cabin test` failed before any test could run (planning,
    /// environment, or invocation failure).
    pub const TEST_ERROR: &str = "cabin::test::error";
    /// `cabin explain` could not load or render the requested
    /// diagnostic.
    pub const EXPLAIN_ERROR: &str = "cabin::explain::error";
    /// Failure to invoke or read from the Ninja backend.
    pub const NINJA_ERROR: &str = "cabin::ninja::error";
    /// `[features]` resolution failed (unknown feature, cycle,
    /// etc.).
    pub const FEATURE_ERROR: &str = "cabin::feature::error";
}

/// Diagnostic adapter for an already-rendered error-chain
/// message.
///
/// This is useful at the CLI boundary, where an area-level coded
/// domain error may still depend on outer `anyhow` context for
/// user-visible details such as the operation being attempted.
pub struct CodedMessage<'a> {
    message: &'a str,
    code: &'static str,
}

impl<'a> CodedMessage<'a> {
    /// Wrap a display-ready `message` with a stable diagnostic
    /// `code`.
    pub const fn new(message: &'a str, code: &'static str) -> Self {
        Self { message, code }
    }
}

impl std::fmt::Debug for CodedMessage<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodedMessage")
            .field("message", &self.message)
            .field("code", &self.code)
            .finish()
    }
}

impl std::fmt::Display for CodedMessage<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for CodedMessage<'_> {}

impl miette::Diagnostic for CodedMessage<'_> {
    fn code<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        Some(Box::new(self.code))
    }
}

/// Render a [`miette::Diagnostic`] to a `String`, no color.
///
/// Used by tests so output stays byte-stable across runs and
/// terminals; production callers use [`render`] so the color
/// choice is honored.
#[cfg(test)]
pub(crate) fn render_to_string(diagnostic: &dyn miette::Diagnostic) -> String {
    let handler = build_handler(GraphicalTheme::unicode_nocolor());
    let mut out = String::new();
    let _ = handler.render_report(&mut out, diagnostic);
    out
}

/// A diagnostic as [`render`] shows it.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
#[error("{message}")]
#[diagnostic(forward(inner))]
struct Shown<'a> {
    /// Without the credentials that the diagnostic's own message repeats.  They
    /// are hidden before miette wraps the message, which can split them.
    message: String,
    #[source_code]
    snippet: Option<NearLabel<'a>>,
    inner: &'a dyn miette::Diagnostic,
}

/// Source text that a snippet shows from [`snippet_start`] on: miette panics
/// when it indents a label by more than `u16::MAX` columns, and a file on one
/// long line can ask for that.
///
/// Outside Verus: `SourceCode` and `SpanContents` are miette's traits, which
/// have no specification.  Assumes that a diagnostic has one label, since a
/// second one is indented from the first.
/// `render_shows_the_text_near_a_label_far_into_a_line` covers it.
struct NearLabel<'a>(&'a dyn SourceCode);

impl std::fmt::Debug for NearLabel<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NearLabel")
    }
}

impl SourceCode for NearLabel<'_> {
    fn read_span<'a>(
        &'a self,
        span: &SourceSpan,
        lines_before: usize,
        lines_after: usize,
    ) -> Result<Box<dyn SpanContents<'a> + 'a>, MietteError> {
        let contents = self.0.read_span(span, lines_before, lines_after)?;
        let (data, start) = (contents.data(), contents.span().offset());
        let cut = snippet_start(&data[..span.offset() - start]);
        if cut == 0 {
            return Ok(contents);
        }
        // miette takes the name from the span alone, which is never cut.
        Ok(Box::new(MietteSpanContents::new(
            &data[cut..],
            (start + cut, data.len() - cut).into(),
            contents.line() + data[..cut].split(|&byte| byte == b'\n').count() - 1,
            contents.column(),
            contents.line_count(),
        )))
    }
}

verus! {

/// A tab, the widest character, takes four columns.
const MAX_BEFORE_LABEL: usize = 1000;

spec fn is_line_start(text: Seq<u8>, at: int) -> bool {
    &&& 0 <= at <= text.len()
    &&& at > 0 ==> text[at - 1] == b'\n'
    &&& forall|i: int| at <= i < text.len() ==> #[trigger] text[i] != b'\n'
}

spec fn in_character(byte: u8) -> bool {
    0x80 <= byte < 0xC0
}

/// Where the snippet starts in `text`, which ends at the label: at the start,
/// or in the label's line if that is too long, but not inside a character.
fn snippet_start(text: &[u8]) -> (start: usize)
    ensures
        start <= text@.len(),
        forall|line: int| #[trigger]
            is_line_start(text@, line) ==> if text@.len() - line <= MAX_BEFORE_LABEL {
                start == 0
            } else {
                &&& line < start && text@.len() - start <= MAX_BEFORE_LABEL
                &&& start < text@.len() ==> !in_character(text@[start as int])
                &&& forall|i: int| text@.len() - MAX_BEFORE_LABEL <= i < start ==> in_character(
                    #[trigger] text@[i],
                )
            },
{
    let mut line = text.len();
    while line > 0 && text[line - 1] != b'\n'
        invariant
            line <= text@.len(),
            forall|i: int| line <= i < text@.len() ==> #[trigger] text@[i] != b'\n',
        decreases line,
    {
        line -= 1;
    }
    assert(forall|other: int| #[trigger] is_line_start(text@, other) ==> other == line) by {
        assert forall|other: int| #[trigger] is_line_start(text@, other) implies other
            == line by {
            assert(other < line ==> text@[line - 1] != b'\n');
            assert(other > line ==> text@[other - 1] != b'\n');
        }
    }
    if text.len() - line <= MAX_BEFORE_LABEL {
        return 0;
    }
    let mut start = text.len() - MAX_BEFORE_LABEL;
    while start < text.len() && 0x80 <= text[start] && text[start] < 0xC0
        invariant
            line < text@.len() - MAX_BEFORE_LABEL <= start <= text@.len(),
            forall|i: int| text@.len() - MAX_BEFORE_LABEL <= i < start ==> in_character(
                #[trigger] text@[i],
            ),
        decreases text@.len() - start,
    {
        start += 1;
    }
    start
}

} // verus!

/// Render a [`miette::Diagnostic`] onto `writer`, emitting ANSI
/// color when the writer reports it supports color.
///
/// The writer capability is the color routing input: the caller
/// encodes the user's color choice in the writer it constructs,
/// so a `NoColor` sink (a `termcolor::StandardStream` built with
/// `ColorChoice::Never`) stays plain even under `--color always`.
///
/// Diagnostics quote untrusted text (a `cabin.toml` snippet, a
/// config key, a registry message), so control characters in the
/// report are escaped. miette's own color is control sequences
/// too, so a report that needed escaping is written without
/// color. The message can also repeat a URL with a password or a
/// token, and those are hidden.
///
/// # Errors
/// Returns an [`io::Error`] if `GraphicalReportHandler::render_report`
/// fails (wrapped via `io::Error::other`), or if writing the
/// rendered bytes to `writer` or flushing it fails.
pub fn render(diagnostic: &dyn miette::Diagnostic, writer: &mut dyn WriteColor) -> io::Result<()> {
    let diagnostic = &Shown {
        message: cabin_core::hide_credentials_in_message(&diagnostic.to_string()),
        snippet: diagnostic.source_code().map(NearLabel),
        inner: diagnostic,
    };
    let plain = render_with(GraphicalTheme::unicode_nocolor(), diagnostic)?;
    let escaped = cabin_core::escape_control_chars_keeping_lines(&plain);
    // The two themes differ only in styles, so the colored report is
    // this plain text plus miette's SGR sequences: when the plain
    // text needed no escaping, every control sequence in the colored
    // one is miette's own.
    let report = if escaped == plain && writer.supports_color() {
        render_with(GraphicalTheme::unicode(), diagnostic)?
    } else {
        escaped
    };
    writer.write_all(report.as_bytes())?;
    writer.flush()
}

fn render_with(theme: GraphicalTheme, diagnostic: &dyn miette::Diagnostic) -> io::Result<String> {
    let mut buf = String::new();
    build_handler(theme)
        .render_report(&mut buf, diagnostic)
        .map_err(io::Error::other)?;
    Ok(buf)
}

/// Construct miette's `GraphicalReportHandler` with cabin's
/// shared layout choices.  Cause-chain rendering is disabled
/// because most domain errors already embed the load-bearing
/// field values in their own message, and re-displaying the
/// source duplicates that text.  Source-spanned snippets
/// continue to render because they come from `source_code` +
/// `labels`, not from the cause chain.
fn build_handler(theme: GraphicalTheme) -> GraphicalReportHandler {
    GraphicalReportHandler::new_themed(theme).without_cause_chain()
}

#[cfg(test)]
mod tests {
    use super::*;
    use miette::Diagnostic;
    use thiserror::Error;

    #[derive(Debug, Error, Diagnostic)]
    #[error("could not find a Cabin workspace")]
    #[diagnostic(
        code(cabin::workspace::manifest_not_found),
        help("run `cabin init` to create a package")
    )]
    struct NotFound;

    /// Checks content only: glyphs and padding are miette's and
    /// may change across its releases.
    #[test]
    fn render_includes_message_code_and_help() {
        let rendered = render_to_string(&NotFound);
        assert!(
            rendered.contains("could not find a Cabin workspace"),
            "missing message in: {rendered:?}"
        );
        assert!(
            rendered.contains("cabin::workspace::manifest_not_found"),
            "missing code in: {rendered:?}"
        );
        assert!(
            rendered.contains("run `cabin init` to create a package"),
            "missing help in: {rendered:?}"
        );
    }

    #[test]
    fn render_emits_ansi_when_writer_supports_color() {
        // `Ansi` always reports `supports_color() == true`.
        let mut sink: termcolor::Ansi<Vec<u8>> = termcolor::Ansi::new(Vec::new());
        render(&NotFound, &mut sink).expect("render should not fail");
        let bytes = sink.into_inner();
        let s = std::str::from_utf8(&bytes).unwrap();
        assert!(
            s.contains('\x1b'),
            "expected ANSI escape for a color-capable writer, got: {s:?}"
        );
    }

    #[derive(Debug, Error, Diagnostic)]
    #[error("invalid manifest {key}")]
    struct Spanned {
        key: String,
        #[source_code]
        src: String,
        #[label("here")]
        span: miette::SourceSpan,
    }

    fn render_colored(diagnostic: &dyn Diagnostic) -> String {
        let mut sink = termcolor::Ansi::new(Vec::new());
        render(diagnostic, &mut sink).expect("render should not fail");
        String::from_utf8(sink.into_inner()).unwrap()
    }

    #[test]
    fn render_escapes_control_characters_from_untrusted_text() {
        let hostile = Spanned {
            key: "\u{1b}]0;title\u{7}".to_owned(),
            src: "name = \"\u{1b}[2J\"".to_owned(),
            span: (0, 4).into(),
        };
        let rendered = render_colored(&hostile);
        assert!(
            !rendered.contains(['\u{1b}', '\u{7}']),
            "control characters reached the terminal: {rendered:?}"
        );
        assert!(rendered.contains(r"invalid manifest \u{1b}]0;title\u{7}"));
        assert!(rendered.contains(r#"name = "\u{1b}[2J""#));
    }

    #[test]
    fn render_keeps_color_and_snippet_for_clean_text() {
        let clean = Spanned {
            key: "key".to_owned(),
            src: "name = \"demo\"".to_owned(),
            span: (0, 4).into(),
        };
        let rendered = render_colored(&clean);
        assert!(rendered.contains('\u{1b}'), "expected color: {rendered:?}");
        assert!(rendered.contains("name = \"demo\""));
        assert!(rendered.contains("here"));
    }

    #[test]
    fn render_shows_the_text_near_a_label_far_into_a_line() {
        // A tab is the widest character, `é` can be cut in two.
        for filler in ["x", "\t", "é"] {
            let line = format!("first = 1\nkey = {} ", filler.repeat(100_000));
            let far = Spanned {
                key: "key".to_owned(),
                span: (line.len(), 5).into(),
                src: format!("{line}wrong, rest\nlast = 1\n"),
            };
            let mut sink = termcolor::NoColor::new(Vec::new());
            render(&far, &mut sink).expect("render should not fail");
            let rendered = String::from_utf8(sink.into_inner()).unwrap();
            assert!(rendered.contains("[2:"), "{filler:?}: {rendered}");
            for shown in [" 2 │ ", " wrong, rest", "here", " 3 │ last = 1"] {
                assert!(rendered.contains(shown), "{filler:?}: {rendered}");
            }
            assert!(!rendered.contains('\u{fffd}'), "{filler:?}: {rendered}");
        }
    }

    #[test]
    fn render_skips_color_when_writer_does_not_support_it() {
        // `NoColor` reports `supports_color() == false`.
        let mut sink: termcolor::NoColor<Vec<u8>> = termcolor::NoColor::new(Vec::new());
        render(&NotFound, &mut sink).expect("render should not fail");
        let bytes = sink.into_inner();
        let s = std::str::from_utf8(&bytes).unwrap();
        assert!(
            !s.contains('\x1b'),
            "writer reports no color support, expected plain bytes: {s:?}"
        );
    }
}
