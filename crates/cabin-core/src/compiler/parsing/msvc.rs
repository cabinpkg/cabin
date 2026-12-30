//! MSVC (`cl.exe` / `lib.exe`) banner version extraction.  Shared
//! by the compiler and archiver paths - Microsoft's library
//! manager prints the same `... Version N.N.N ...` shape.
//!
//! Outside Verus, like the choice of the compiler kind in the parent
//! module: `str::contains` and `str::split` have no specification.
//! `cxx_banner_corpus` holds the recorded wordings.

use crate::compiler::identity::CompilerVersion;

/// The first dotted number on a line that names the vendor. What stands
/// around it depends on the language of the tool: the Korean `cl` ends
/// in `19.50.35722(x64)`.
pub(super) fn parse_version(lines: &[&str]) -> Option<CompilerVersion> {
    lines
        .iter()
        .filter(|line| line.contains("Microsoft"))
        .flat_map(|line| line.split_whitespace())
        .filter_map(|word| word.split('(').next())
        .filter(|word| word.contains('.'))
        .find_map(CompilerVersion::parse)
}

/// The triple for the architecture the `cl.exe` banner names, the one
/// it builds for. The language of the tool decides where the vendor and
/// the architecture stand on that line.
pub(super) fn parse_target(lines: &[&str]) -> Option<String> {
    let banner = lines
        .iter()
        .find(|line| line.contains("(R)") && line.contains("C/C++"))?;
    let arch = banner
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|word| match word {
            "x64" => Some("x86_64"),
            "x86" => Some("i686"),
            "ARM64" => Some("aarch64"),
            "ARM" => Some("armv7"),
            _ => None,
        })?;
    Some(format!("{arch}-pc-windows-msvc"))
}
