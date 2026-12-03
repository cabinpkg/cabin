//! Source-file language classification.
//!
//! Cabin treats C/C++ as related but distinct source
//! languages.  The build planner consults this module to decide
//! which compiler driver and which standard to use for each
//! source file in a `library` / `executable` / `test` / `example`
//! target.  The same target may carry both `.c` and `.cc` sources;
//! classification is per-file.
//!
//! ## Recognized extensions
//!
//! | Extension | Language |
//! | ---------------------------------- | -------- |
//! | `.c` | [`SourceLanguage::C`] |
//! | `.cc`, `.cpp`, `.cxx`, `.c++`, `.C` | [`SourceLanguage::Cxx`] |
//!
//! Assembly sources are assembled rather than compiled, so they have
//! no language standard and [`classify_assembly`] classifies them
//! separately: `.S` is [`AssemblySyntax::Gnu`], `.asm` is
//! [`AssemblySyntax::Masm`].
//!
//! Headers (`.h`, `.hh`, `.hpp`) are not classified here - they
//! are not compiled as standalone translation units.  Anything
//! outside the table above returns `None` so callers can surface
//! a clear "unrecognized source extension" diagnostic instead of
//! silently picking the wrong compiler.

use camino::Utf8Path;

/// Source-file language as observed by the build planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SourceLanguage {
    /// A C translation unit (`.c`).
    C,
    /// A C++ translation unit (`.cc`, `.cpp`, `.cxx`, `.c++`,
    /// `.C`).
    Cxx,
}

impl SourceLanguage {
    /// Stable lower-case identifier suitable for diagnostics,
    /// JSON output, and rule names: `c` for C and `cxx` for C++.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cxx => "cxx",
        }
    }

    /// Human-readable label used in error messages so the
    /// language is unambiguous to the user.
    pub const fn human_label(self) -> &'static str {
        match self {
            Self::C => "C",
            Self::Cxx => "C++",
        }
    }
}

impl std::fmt::Display for SourceLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_key())
    }
}

/// Classify a source file by its filename extension.  Returns
/// `None` when the extension is missing or unrecognized.
///
/// Extension matching is case-sensitive on the lower-case forms
/// (`.c`, `.cc`, `.cpp`, `.cxx`, `.c++`) and accepts the
/// upper-case `.C` extension that traditionally indicates a C++
/// translation unit on POSIX systems.  A C++ module source
/// ([`is_module_source`]) is a C++ source.
pub fn classify_source(path: &Utf8Path) -> Option<SourceLanguage> {
    // Lower-casing the extension would classify `.C` (C++) as `.c` (C).
    let ext = path.extension()?;
    match ext {
        "c" => Some(SourceLanguage::C),
        "cc" | "cpp" | "cxx" | "c++" | "C" => Some(SourceLanguage::Cxx),
        _ if MODULE_EXTENSIONS.contains(&ext) => Some(SourceLanguage::Cxx),
        _ => None,
    }
}

/// The extensions of a C++ module source: `.cppm`, `.ccm`, `.cxxm`,
/// and `.c++m`, which Clang names, and MSVC's `.ixx`.
pub const MODULE_EXTENSIONS: [&str; 5] = ["cppm", "ccm", "cxxm", "c++m", "ixx"];

/// Whether `path` is a C++ source other sources import: a module
/// interface unit or a partition, which its extension says it is.  No
/// compiler tells one from the source without compiling it.
pub fn is_module_source(path: &Utf8Path) -> bool {
    path.extension()
        .is_some_and(|ext| MODULE_EXTENSIONS.contains(&ext))
}

/// Assembler syntax of an assembly source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssemblySyntax {
    /// Preprocessed GNU assembly (`.S`), assembled by the GCC/Clang
    /// driver.
    Gnu,
    /// MASM (`.asm`), assembled by the `ml64.exe` beside `cl.exe`.
    Masm,
}

/// Classify an assembly source by its filename extension, or `None`
/// for anything else (including every [`classify_source`] extension).
pub fn classify_assembly(path: &Utf8Path) -> Option<AssemblySyntax> {
    match path.extension()? {
        "S" => Some(AssemblySyntax::Gnu),
        "asm" => Some(AssemblySyntax::Masm),
        _ => None,
    }
}

/// Pick the link-driver language for a target whose objects
/// span the supplied set of source languages.
///
/// **Rule:** if any object came from a C++ source (or any
/// transitively linked library declares any C++ object), the
/// link driver is the C++ compiler.  Otherwise the C compiler
/// drives the link.  The C++ driver pulls in the C++ runtime
/// (`libstdc++` / `libc++`), which is required for any
/// translation unit that uses C++; the C driver omits that
/// runtime, which is correct for pure-C link lines.
///
/// Returns [`SourceLanguage::Cxx`] for an empty input - an
/// executable built only from assembly - because the C++ driver is
/// the one Cabin always validates (and the one that assembled the
/// objects on GNU); the C compiler may be an unchecked host default.
pub fn link_driver_language(languages: &[SourceLanguage]) -> SourceLanguage {
    if languages.is_empty() || languages.contains(&SourceLanguage::Cxx) {
        SourceLanguage::Cxx
    } else {
        SourceLanguage::C
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;

    #[test]
    fn classifies_c_extension_as_c() {
        assert_eq!(
            classify_source(&Utf8PathBuf::from("foo.c")),
            Some(SourceLanguage::C)
        );
        assert_eq!(
            classify_source(&Utf8PathBuf::from("src/lib.c")),
            Some(SourceLanguage::C)
        );
    }

    #[test]
    fn classifies_cpp_extensions_as_cxx() {
        for ext in ["cc", "cpp", "cxx", "c++", "C"] {
            let path = Utf8PathBuf::from(format!("src/file.{ext}"));
            assert_eq!(
                classify_source(&path),
                Some(SourceLanguage::Cxx),
                "extension `.{ext}` must classify as C++"
            );
        }
    }

    #[test]
    fn classification_is_case_sensitive_for_lower_case_only() {
        assert_eq!(
            classify_source(&Utf8PathBuf::from("file.C")),
            Some(SourceLanguage::Cxx)
        );
        assert!(classify_source(&Utf8PathBuf::from("file.CPP")).is_none());
        for module in ["greet.cppm", "greet.ixx", "a/part.c++m"] {
            let module = Utf8PathBuf::from(module);
            assert_eq!(classify_source(&module), Some(SourceLanguage::Cxx));
            assert!(is_module_source(&module));
        }
        assert!(!is_module_source(&Utf8PathBuf::from("greet.cpp")));
    }

    #[test]
    fn classification_returns_none_for_unknown_or_missing_extension() {
        assert!(classify_source(&Utf8PathBuf::from("file")).is_none());
        assert!(classify_source(&Utf8PathBuf::from("file.h")).is_none());
        assert!(classify_source(&Utf8PathBuf::from("file.hpp")).is_none());
        assert!(classify_source(&Utf8PathBuf::from("file.txt")).is_none());
    }

    #[test]
    fn link_driver_is_cxx_when_any_source_is_cpp() {
        assert_eq!(
            link_driver_language(&[SourceLanguage::Cxx]),
            SourceLanguage::Cxx
        );
        assert_eq!(
            link_driver_language(&[SourceLanguage::C, SourceLanguage::Cxx]),
            SourceLanguage::Cxx
        );
        assert_eq!(
            link_driver_language(&[SourceLanguage::Cxx, SourceLanguage::C]),
            SourceLanguage::Cxx
        );
        assert_eq!(link_driver_language(&[]), SourceLanguage::Cxx);
    }

    #[test]
    fn link_driver_is_c_when_every_source_is_c() {
        assert_eq!(
            link_driver_language(&[SourceLanguage::C]),
            SourceLanguage::C
        );
        assert_eq!(
            link_driver_language(&[SourceLanguage::C, SourceLanguage::C]),
            SourceLanguage::C
        );
    }
}
