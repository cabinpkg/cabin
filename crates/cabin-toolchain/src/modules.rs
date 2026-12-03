//! Whether, and how, a detected C++ compiler builds C++ modules.

use camino::{Utf8Path, Utf8PathBuf};

use cabin_core::{CompilerKind, ToolchainDetectionReport};
use cabin_driver::{ModuleFormat, ModuleSupport};

/// How `report`'s C++ compiler builds C++ modules, or the reason it
/// cannot, which completes "this toolchain cannot build C++ modules:".
///
/// The oldest versions are the ones whose scanner writes the P1689
/// format: Clang 16 with `clang-scan-deps`, which is a separate
/// program some installations leave out, and GCC 14.  A version Cabin
/// could not read is taken to be new enough.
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
            Err("Cabin builds C++ modules with Clang and GCC only".to_owned())
        }
        CompilerKind::Unknown => Err("Cabin does not know its C++ compiler".to_owned()),
    }
}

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
