//! MSVC (`cl.exe` / `lib.exe`) banner version extraction.  Shared
//! by the compiler and archiver paths - Microsoft's library
//! manager prints the same `... Version N.N.N ...` shape.

use crate::compiler::identity::CompilerVersion;

/// The first dotted number on a line that names the vendor. The word
/// before it depends on the language of the tool.
pub(super) fn parse_version(lines: &[&str]) -> Option<CompilerVersion> {
    lines
        .iter()
        .filter(|line| line.contains("Microsoft"))
        .flat_map(|line| line.split_whitespace())
        .filter(|word| word.contains('.'))
        .find_map(CompilerVersion::parse)
}

/// The triple named by the `cl.exe` banner's trailing architecture
/// word (`... for x64`, localized `... f\u{fc}r ARM64`), the one it
/// builds for.
pub(super) fn parse_target(lines: &[&str]) -> Option<String> {
    let banner = lines.iter().find(|line| line.starts_with("Microsoft"))?;
    let arch = match banner.split_whitespace().last()? {
        "x64" => "x86_64",
        "x86" => "i686",
        "ARM64" => "aarch64",
        "ARM" => "armv7",
        _ => return None,
    };
    Some(format!("{arch}-pc-windows-msvc"))
}
