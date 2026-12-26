use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use cabin_driver::Dialect;

use crate::error::ToolchainError;
use crate::path_search::{find_with_exe_suffix, looks_like_relative_path, search_path};

/// Detect a usable Ninja binary on the host.
///
/// # Errors
/// Returns [`ToolchainError::BadEnvOverride`] when the `NINJA`
/// environment variable is set but does not point at an executable,
/// and [`ToolchainError::NoNinja`] when no `ninja` binary is found on
/// `PATH`.
pub fn locate_ninja() -> Result<PathBuf, ToolchainError> {
    find_ninja(&|v| std::env::var_os(v))
}

// Not `resolve::locate`: `NINJA` may name a non-UTF-8 path, and the
// MSVC registry fallback there must not hand back `cl.exe` as Ninja.
fn find_ninja(env: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf, ToolchainError> {
    let probe = Path::is_file;
    let Some(value) = env("NINJA") else {
        return search_path(OsStr::new("ninja"), env, &probe).ok_or(ToolchainError::NoNinja);
    };
    let path = Path::new(&value);
    let found = if path.is_absolute() || looks_like_relative_path(&value.to_string_lossy()) {
        if probe(path) {
            Some(path.to_path_buf())
        } else {
            find_with_exe_suffix(path, &probe)
        }
    } else {
        search_path(&value, env, &probe)
    };
    found.ok_or_else(|| ToolchainError::BadEnvOverride {
        var: "NINJA".to_owned(),
        value: value.to_string_lossy().into_owned(),
    })
}

/// Whether the Ninja at `ninja` reads `build_file` as it is written,
/// in UTF-8.  ASCII reads the same in every encoding, but for a response
/// file's header see `ascii_but_for_header`.  For anything else a
/// Windows Ninja is asked: one that reports another encoding decodes the
/// file, and the command lines in it, in the system code page, and one
/// older than 1.11 cannot say.  Only a Windows Ninja has the question,
/// so call this only on Windows.
pub fn ninja_reads_as_written(ninja: &Path, build_file: &[u8]) -> bool {
    build_file
        .split(|byte| *byte == b'\n')
        .all(ascii_but_for_header)
        || Command::new(ninja)
            .args(["-t", "wincodepage"])
            .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
            .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && output
                        .stdout
                        .split(|byte| *byte == b'\n')
                        .any(|line| line.trim_ascii_end() == b"Build file encoding: UTF-8")
            })
}

/// Whether `line` of a `build.ninja` is ASCII, not counting the U+FEFF
/// that heads an MSVC response file where Cabin writes it: first in the
/// value of an edge's `rsp_head` or `rspfile_content` binding.  Ninja
/// copies those bytes into the response file as they are.
fn ascii_but_for_header(line: &[u8]) -> bool {
    let header = Dialect::Msvc.response_file_header().as_bytes();
    let binding = line.trim_ascii_start();
    let value = [&b"rsp_head = "[..], b"rspfile_content = "]
        .iter()
        .find_map(|name| binding.strip_prefix(*name)?.strip_prefix(header));
    match value {
        Some(rest) if binding.len() < line.len() => rest.is_ascii(),
        _ => line.is_ascii(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::collections::HashMap;

    fn fake_env(map: HashMap<&'static str, OsString>) -> impl Fn(&str) -> Option<OsString> {
        move |k| map.get(k).cloned()
    }

    #[cfg(unix)]
    fn make_executable(dir: &assert_fs::TempDir, name: &str) -> PathBuf {
        use assert_fs::prelude::*;
        use std::os::unix::fs::PermissionsExt;
        let child = dir.child(name);
        child.write_str("#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(child.path()).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(child.path(), perms).unwrap();
        child.path().to_path_buf()
    }

    #[cfg(unix)]
    #[test]
    fn env_override_uses_the_provided_value() {
        let dir = assert_fs::TempDir::new().unwrap();
        let ninja = make_executable(&dir, "my-ninja");

        let mut env = HashMap::new();
        env.insert("NINJA", OsString::from(ninja.to_str().unwrap()));
        env.insert("PATH", OsString::from(""));

        let found = find_ninja(&fake_env(env)).unwrap();
        assert_eq!(found, ninja);
    }

    // Linux only: macOS file systems reject non-UTF-8 names.
    #[cfg(target_os = "linux")]
    #[test]
    fn env_override_accepts_a_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let dir = assert_fs::TempDir::new().unwrap();
        let ninja = make_executable(&dir, "ninja");
        let renamed = dir.path().join(OsStr::from_bytes(b"ninja-\xff"));
        std::fs::rename(&ninja, &renamed).unwrap();

        let mut env = HashMap::new();
        env.insert("NINJA", renamed.as_os_str().to_owned());
        env.insert("PATH", OsString::from(""));

        assert_eq!(find_ninja(&fake_env(env)).unwrap(), renamed);
    }

    #[test]
    fn env_override_pointing_at_missing_file_errors() {
        let dir = assert_fs::TempDir::new().unwrap();
        let missing = dir.path().join("missing-ninja");

        let mut env = HashMap::new();
        env.insert("NINJA", missing.as_os_str().to_owned());
        env.insert("PATH", OsString::from(""));

        let err = find_ninja(&fake_env(env)).unwrap_err();
        match err {
            ToolchainError::BadEnvOverride { var, value } => {
                assert_eq!(var, "NINJA");
                assert_eq!(value, missing.to_string_lossy());
            }
            ToolchainError::NoNinja => panic!("expected BadEnvOverride, got NoNinja"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn searches_path_when_env_unset() {
        let dir = assert_fs::TempDir::new().unwrap();
        let ninja = make_executable(&dir, "ninja");

        let mut env = HashMap::new();
        env.insert("PATH", OsString::from(dir.path().to_str().unwrap()));

        let found = find_ninja(&fake_env(env)).unwrap();
        assert_eq!(
            std::fs::canonicalize(&found).unwrap(),
            std::fs::canonicalize(&ninja).unwrap()
        );
    }

    /// A Ninja that answers every question with `answer`.
    fn answering_ninja(dir: &assert_fs::TempDir, name: &str, answer: &str, status: u8) -> PathBuf {
        #[cfg(unix)]
        let ninja = make_executable(dir, name);
        #[cfg(windows)]
        let ninja = dir.path().join(format!("{name}.bat"));
        let script = if cfg!(windows) {
            format!("@echo {answer}\r\n@exit /b {status}\r\n")
        } else {
            format!("#!/bin/sh\necho \"{answer}\"\nexit {status}\n")
        };
        std::fs::write(&ninja, script).unwrap();
        ninja
    }

    #[test]
    fn a_non_ascii_build_file_needs_a_ninja_that_reads_utf8() {
        let dir = assert_fs::TempDir::new().unwrap();
        let ascii = b"build a: b";
        // The header where Cabin writes it, and the same character
        // anywhere else.
        let headed = "  rsp_head = \u{feff}/nologo\n  rspfile_content = \u{feff}/nologo".as_bytes();
        let elsewhere = [
            "  command = cl /DA=\u{feff}",
            "  rsp_head = \u{feff}/nologo /DA=\u{feff}",
            "  rspfile_content = \u{feff}\u{feff}/nologo",
            "rsp_head = \u{feff}/nologo",
        ];
        let other = "build \u{e9}: b".as_bytes();
        for (name, answer, status, reads) in [
            ("utf8", "Build file encoding: UTF-8", 0, true),
            ("failed", "Build file encoding: UTF-8", 1, false),
            ("ansi", "Build file encoding: ANSI", 0, false),
            ("old", "unknown tool 'wincodepage'", 1, false),
        ] {
            let ninja = answering_ninja(&dir, name, answer, status);
            assert!(ninja_reads_as_written(&ninja, ascii), "{name}");
            assert!(ninja_reads_as_written(&ninja, headed), "{name}");
            for text in elsewhere {
                let read = ninja_reads_as_written(&ninja, text.as_bytes());
                assert_eq!(read, reads, "{name}: {text:?}");
            }
            assert_eq!(ninja_reads_as_written(&ninja, other), reads, "{name}");
        }
    }

    #[test]
    fn returns_not_found_when_nothing_matches() {
        let mut env = HashMap::new();
        env.insert("PATH", OsString::from(""));
        let err = find_ninja(&fake_env(env)).unwrap_err();
        assert_matches!(err, ToolchainError::NoNinja);
    }
}
