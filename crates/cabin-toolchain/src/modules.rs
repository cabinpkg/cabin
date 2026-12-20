//! Whether, and how, a detected C++ compiler builds C++ modules.

use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::verus;
#[cfg(verus_only)]
use vstd::prelude::{FnWithRequiresEnsures, SpecOrd, View};

use cabin_core::{CompilerIdentity, CompilerKind, CompilerVersion, ToolchainDetectionReport};
use cabin_driver::{ModuleFormat, ModuleSupport};

/// How `report`'s C++ compiler builds C++ modules, or the reason it
/// cannot, which completes "this toolchain cannot build C++ modules:".
///
/// Cabin supports P1689 scans with Clang 16 or newer and its separate
/// `clang-scan-deps` program, GCC 14 or newer and MSVC 19.34 or newer.
/// Only Clang and GCC accept an unknown version.
///
/// # Errors
/// See above.
pub fn module_support(report: &ToolchainDetectionReport) -> Result<ModuleSupport, String> {
    let Some(cxx) = &report.cxx else {
        return Err("it has no C++ compiler".to_owned());
    };
    let older_than = |major: u32| {
        cxx.identity
            .version
            .as_ref()
            .filter(|version| version.major < major)
    };
    match cxx.identity.kind {
        CompilerKind::Clang => {
            if let Some(version) = older_than(16) {
                return Err(format!("Clang {version} is older than Clang 16"));
            }
            let scanner = clang_scan_deps(&cxx.path).ok_or_else(|| {
                format!(
                    "`clang-scan-deps`, which finds the modules a source imports, is not installed beside `{}`",
                    cxx.path
                )
            })?;
            Ok(ModuleSupport {
                format: ModuleFormat::Clang,
                scanner: Some(scanner),
                scan_compiler: cxx.path.canonicalize_utf8().ok(),
            })
        }
        CompilerKind::Gcc => match older_than(14) {
            Some(version) => Err(format!("GCC {version} is older than GCC 14")),
            None => Ok(ModuleSupport {
                format: ModuleFormat::Gcc,
                scanner: None,
                scan_compiler: None,
            }),
        },
        CompilerKind::AppleClang => Err(
            "Apple Clang comes without `clang-scan-deps`, which finds the modules a source imports; use LLVM's Clang or GCC"
                .to_owned(),
        ),
        CompilerKind::Msvc | CompilerKind::ClangCl => {
            msvc_support(&cxx.identity, CompilerVersion::to_display_string)
        }
        CompilerKind::Unknown => Err("Cabin does not know its C++ compiler".to_owned()),
    }
}

verus! {

/// Filter [`module_support`] for the compile database that `cabin tidy` generates.
///
/// # Errors
/// Reject MSVC module maps because `clang-tidy` cannot read their IFC files.
pub fn tidy_module_support(support: ModuleSupport) -> (result: Result<ModuleSupport, String>)
    ensures
        match support.format {
            ModuleFormat::Msvc => result matches Err(message)
                && message@ == "clang-tidy cannot read MSVC compiled module interfaces"@,
            _ => result == Ok(support),
        },
{
    match support.format {
        ModuleFormat::Msvc => Err(
            "clang-tidy cannot read MSVC compiled module interfaces".to_owned(),
        ),
        _ => Ok(support),
    }
}

/// VS 17.3 could put `is-interface` on the scan rule. Cabin needs it
/// on the provider to identify internal partitions, so it uses the
/// same minimum as [CMake].
///
/// Verus cannot check `std::fmt`. The caller supplies the numeric version
/// formatter, exercised by `msvc_scans_require_a_known_toolset_and_microsoft_driver`.
///
/// [CMake]: https://github.com/Kitware/CMake/commit/0e9782b336dbfd544257bee1da9a63cf84cfb058
fn msvc_support<F: Fn(&CompilerVersion) -> String>(
    compiler: &CompilerIdentity, display: F,
) -> (result: Result<ModuleSupport, String>)
    requires forall|v: &CompilerVersion| display.requires((v,)),
    ensures
        result is Ok <==> compiler.kind is Msvc && (compiler.version matches Some(v)
            && (v.major > 19 || (v.major == 19 && (v.minor matches Some(m) && m >= 34)))),
        result matches Ok(s) ==> s.format is Msvc && s.scanner is None && s.scan_compiler is None,
        result matches Err(message) ==> {
            let reason = if !(compiler.kind is Msvc) {
                "Cabin does not support C++ modules with clang-cl"@
            } else if compiler.version is None {
                "Cabin could not read the MSVC version. C++ modules require MSVC 19.34 or later"@
            } else {
                "C++ modules require MSVC 19.34 (Visual Studio 2022 17.4) or later"@
            };
            match compiler.version {
                None => message@ == reason,
                Some(v) => exists|text: String| #[trigger] display.ensures((&v,), text)
                    && message@ == (reason + " (detected "@ + text@).push(')'),
            }
        },
{
    let reason = if !matches!(compiler.kind, CompilerKind::Msvc) {
        "Cabin does not support C++ modules with clang-cl"
    } else if let Some(v) = &compiler.version {
        if v.major > 19 || (v.major == 19 && matches!(v.minor, Some(m) if m >= 34)) {
            return Ok(ModuleSupport { format: ModuleFormat::Msvc, scanner: None, scan_compiler: None });
        }
        "C++ modules require MSVC 19.34 (Visual Studio 2022 17.4) or later"
    } else {
        "Cabin could not read the MSVC version. C++ modules require MSVC 19.34 or later"
    };
    let mut message = reason.to_owned();
    if let Some(v) = &compiler.version {
        let text = display(v);
        message.push_str(" (detected ");
        message.push_str(&text);
        message.push(')');
    }
    Err(message)
}

} // verus!

/// The `clang-scan-deps` of the Clang at `compiler`: beside it under
/// its version suffix (`clang++-18` has `clang-scan-deps-18`), or
/// beside the file `compiler` links to, where a distribution that
/// links its compilers into a shared `bin` keeps the rest of the
/// release.
fn clang_scan_deps(compiler: &Utf8Path) -> Option<Utf8PathBuf> {
    let file = compiler.file_name()?;
    let (stem, exe) = file
        .strip_suffix(".exe")
        .map_or((file, ""), |stem| (stem, ".exe"));
    let version = stem
        .rsplit_once("clang++")
        .or_else(|| stem.rsplit_once("clang"))
        .map_or("", |(_, version)| version);
    let beside = compiler.with_file_name(format!("clang-scan-deps{version}{exe}"));
    let linked = compiler
        .canonicalize_utf8()
        .map(|real| real.with_file_name(format!("clang-scan-deps{exe}")));
    std::iter::once(beside)
        .chain(linked)
        .find(|scanner| scanner.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    #[test]
    fn msvc_scans_require_a_known_toolset_and_microsoft_driver() {
        let support = |compiler: &CompilerIdentity| {
            let ar = cabin_core::parse_ar_version_output("GNU ar 2.40");
            module_support(&ToolchainDetectionReport {
                cxx: Some(cabin_core::ToolDetection {
                    path: "cl.exe".into(),
                    capabilities: cabin_core::derive_cxx_capabilities(compiler),
                    identity: compiler.clone(),
                }),
                cc: None,
                ar: cabin_core::ToolDetection {
                    path: "ar".into(),
                    capabilities: cabin_core::derive_ar_capabilities(&ar),
                    identity: ar,
                },
            })
        };
        let mut cl = cabin_core::parse_cxx_version_output(
            "Microsoft (R) C/C++ Optimizing Compiler Version 19.34.31937 for x64",
        );
        assert_eq!(support(&cl).unwrap().format, ModuleFormat::Msvc);
        assert!(support(&cl).and_then(tidy_module_support).is_err());
        cl.kind = CompilerKind::ClangCl;
        assert!(
            support(&cl)
                .unwrap_err()
                .ends_with("clang-cl (detected 19.34.31937)")
        );
        cl.kind = CompilerKind::Msvc;
        cl.version.as_mut().unwrap().minor = Some(33);
        let old = support(&cl).unwrap_err();
        assert!(old.contains("19.34") && old.ends_with(" (detected 19.33.31937)"));
        cl.version = None;
        let unknown = support(&cl).unwrap_err();
        assert!(
            unknown.contains("could not read the MSVC version") && !unknown.contains("detected")
        );
    }

    /// The scanner is found beside the compiler under the compiler's
    /// version suffix, and beside what an unversioned link leads to.
    #[test]
    fn clang_scan_deps_is_found_beside_the_compiler_or_what_it_links_to() {
        let dir = TempDir::new().unwrap();
        let utf8 = |path: &str| Utf8PathBuf::from_path_buf(dir.path().join(path)).unwrap();
        for file in ["bin/clang++-18", "bin/clang-scan-deps-18", "llvm/clang++"] {
            dir.child(file).touch().unwrap();
        }
        assert_eq!(
            clang_scan_deps(&utf8("bin/clang++-18")),
            Some(utf8("bin/clang-scan-deps-18"))
        );
        assert_eq!(clang_scan_deps(&utf8("llvm/clang++")), None);

        dir.child("llvm/clang-scan-deps").touch().unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(utf8("llvm/clang++"), utf8("bin/c++")).unwrap();
            let found = clang_scan_deps(&utf8("bin/c++")).unwrap();
            assert_eq!(found.file_name(), Some("clang-scan-deps"));
            assert_eq!(found.parent().unwrap().file_name(), Some("llvm"));
        }
    }
}
