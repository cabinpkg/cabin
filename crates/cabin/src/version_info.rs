//! Typed model and deterministic formatter for `cabin version`.
//!
//! `cabin version` and `cabin --version` share this formatter:
//!
//! - the concise form (`cabin version`) prints `cabin <semver>`;
//! - the verbose form (`cabin version -v`, or the global
//!   `cabin -v version`) prints a cargo-style key/value block.
//!
//! Only verbose output probes the OS identity, through `sw_vers`
//! on macOS and through the `os_info` crate elsewhere, which reads
//! OS release files and runs platform tools (`lsb_release`,
//! `getconf`, …). Neither touches the network.

use std::fmt::Write as _;

/// Output mode requested by the CLI caller.  `cli::version` maps
/// global verbosity to a mode, so this module stays decoupled from
/// `cabin_core::Verbosity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VersionOutputMode {
    /// Concise single-line release-name + semver.
    Concise,
    /// Cargo-style verbose block, headed by the release line
    /// and followed by labeled key/value rows.
    Verbose,
}

/// Inputs for Cabin's version output.
#[derive(Debug, Clone)]
pub(crate) struct VersionInfo {
    /// Always present - driven by the workspace's
    /// `[workspace.package] version` field.
    cabin_version: String,
    /// Probing the OS can spawn platform tools. Only the verbose
    /// formatter needs it.
    detect_os: fn() -> String,
}

impl VersionInfo {
    pub(crate) fn current() -> Self {
        Self {
            cabin_version: env!("CARGO_PKG_VERSION").to_owned(),
            detect_os: detect_os_string,
        }
    }

    /// Render the requested output mode into a fresh `String`.
    /// Trailing newline is included for both modes so a CLI
    /// caller can write the result as it is.
    pub(crate) fn format(&self, mode: VersionOutputMode) -> String {
        match mode {
            VersionOutputMode::Concise => format!("cabin {}\n", self.cabin_version),
            VersionOutputMode::Verbose => self.format_verbose(),
        }
    }

    fn format_verbose(&self) -> String {
        let mut out = String::with_capacity(256);

        let _ = writeln!(out, "cabin {}", self.cabin_version);
        let _ = writeln!(out, "release: {}", self.cabin_version);
        let _ = writeln!(out, "os: {}", (self.detect_os)());
        out
    }
}

/// The running OS as `Mac OS <version> [64-bit]`, with the version as
/// `sw_vers` prints it, e.g.  `Mac OS 26.4.1 [64-bit]`.
#[cfg(target_os = "macos")]
fn detect_os_string() -> String {
    let output = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .env_clear()
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout);
            format!("Mac OS {} [64-bit]", version.trim_end())
        }
        _ => "Mac OS [64-bit]".to_owned(),
    }
}

/// The running OS in the same form as cargo's own `os:` line -
/// `<OS> <version> [<bitness>]`, e.g.  `Ubuntu 24.04 [64-bit]`.
#[cfg(not(target_os = "macos"))]
fn detect_os_string() -> String {
    let info = os_info::get();

    let os_type = info.os_type();
    let version = info.version();
    let bitness = info.bitness();

    let mut buf = String::new();
    let _ = write!(buf, "{os_type}");

    // `os_info::Version::Unknown` renders as the literal
    // `Unknown` - skip that case so the row reads cleanly on
    // platforms where a version is unavailable.
    if !matches!(version, os_info::Version::Unknown) {
        let _ = write!(buf, " {version}");
    }

    if !matches!(bitness, os_info::Bitness::Unknown) {
        let _ = write!(buf, " [{bitness}]");
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concise_format_prints_the_release_without_probing_the_os() {
        let info = VersionInfo {
            cabin_version: "x.y.z".to_owned(),
            detect_os: || panic!("concise output must not probe the OS"),
        };
        assert_eq!(info.format(VersionOutputMode::Concise), "cabin x.y.z\n");
    }

    #[test]
    fn verbose_format_emits_release_and_os() {
        let info = VersionInfo {
            cabin_version: "x.y.z".to_owned(),
            detect_os: || "Ubuntu 24.04 [64-bit]".to_owned(),
        };
        let out = info.format(VersionOutputMode::Verbose);
        let expected = "\
cabin x.y.z
release: x.y.z
os: Ubuntu 24.04 [64-bit]
";
        assert_eq!(out, expected);
    }
}
