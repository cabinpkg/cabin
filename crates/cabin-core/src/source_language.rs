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
//! | `.c`, `.m` (Objective-C) | [`SourceLanguage::C`] |
//! | `.cc`, `.cpp`, `.cxx`, `.c++`, `.C`, `.mm` (Objective-C++) | [`SourceLanguage::Cxx`] |
//! | `.cppm`, `.ccm`, `.cxxm`, `.c++m`, `.ixx` | [`SourceLanguage::Cxx`] (module) |
//!
//! Assembly sources are assembled rather than compiled, so they have
//! no language standard and [`classify_assembly`] classifies them
//! separately: `.S` is [`AssemblySyntax::Gnu`], `.asm` is
//! [`AssemblySyntax::Masm`].
//!
//! Header units are declared explicitly, independently of a header's
//! extension. Anything outside the table above returns `None` so
//! callers can surface an "unrecognized source extension" diagnostic
//! instead of silently picking the wrong compiler.

use camino::Utf8Path;
use vstd::prelude::*;

#[cfg(verus_only)]
pub use crate::trusted::extension;

verus! {

/// The supported module suffixes, independent of the lookup table.
pub open spec fn module_extension(ext: Option<Seq<char>>) -> bool {
    ||| ext == Some("cppm"@)
    ||| ext == Some("ccm"@)
    ||| ext == Some("cxxm"@)
    ||| ext == Some("c++m"@)
    ||| ext == Some("ixx"@)
}

/// Sources that take the C compiler driver and C language standard.
pub open spec fn c_extension(ext: Option<Seq<char>>) -> bool {
    ext == Some("c"@) || ext == Some("m"@)
}

/// Sources that take the C++ compiler driver and C++ language standard.
pub open spec fn cxx_extension(ext: Option<Seq<char>>) -> bool {
    ||| ext == Some("cc"@)
    ||| ext == Some("cpp"@)
    ||| ext == Some("cxx"@)
    ||| ext == Some("c++"@)
    ||| ext == Some("C"@)
    ||| ext == Some("mm"@)
    ||| module_extension(ext)
}

} // verus!

/// Source-file language as observed by the build planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[verus_verify]
pub enum SourceLanguage {
    /// C (`.c`) or Objective-C (`.m`), as selected by the driver.
    C,
    /// C++, including a module source, or Objective-C++ (`.mm`), as
    /// selected by the driver.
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
/// (`.c`, `.m`, `.cc`, `.cpp`, `.cxx`, `.c++`, `.mm`) and accepts the
/// upper-case `.C` extension that traditionally indicates a C++
/// translation unit on POSIX systems.  A C++ module source
/// ([`is_module_source`]) is a C++ source.
#[verus_spec(language =>
    ensures
        language == Some(SourceLanguage::C) <==> c_extension(extension(path)),
        language == Some(SourceLanguage::Cxx) <==> cxx_extension(extension(path)),
)]
pub fn classify_source(path: &Utf8Path) -> Option<SourceLanguage> {
    // Lower-casing the extension would classify `.C` (C++) as `.c` (C).
    let ext = path.extension()?;
    if ext == "c" || ext == "m" {
        Some(SourceLanguage::C)
    } else if ["cc", "cpp", "cxx", "c++", "C", "mm"].contains(&ext)
        || MODULE_EXTENSIONS.contains(&ext)
    {
        Some(SourceLanguage::Cxx)
    } else {
        None
    }
}

/// The extensions of a C++ module source: `.cppm`, `.ccm`, `.cxxm`,
/// and `.c++m`, which Clang names, and MSVC's `.ixx`.
#[verus_verify]
pub const MODULE_EXTENSIONS: [&str; 5] = ["cppm", "ccm", "cxxm", "c++m", "ixx"];

/// Whether `path` is a C++ source other sources import: a module
/// interface unit or a partition, which its extension says it is.  No
/// compiler tells one from the source without compiling it.
#[verus_spec(module =>
    ensures
        module == module_extension(extension(path)),
)]
pub fn is_module_source(path: &Utf8Path) -> bool {
    match path.extension() {
        Some(ext) => MODULE_EXTENSIONS.contains(&ext),
        None => false,
    }
}

/// Whether `path` is an Objective-C++ source.  Neither GCC nor Clang
/// lets one import a C++ module or a header unit.
#[verus_spec(objective =>
    ensures
        objective == (extension(path) == Some("mm"@)),
)]
pub fn is_objective_cxx(path: &Utf8Path) -> bool {
    matches!(path.extension(), Some(ext) if ext == "mm")
}

/// Assembler syntax of an assembly source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum AssemblySyntax {
    /// Preprocessed GNU assembly (`.S`), assembled by the GCC/Clang
    /// driver.
    Gnu,
    /// MASM (`.asm`), assembled by the `ml64.exe` beside `cl.exe`.
    Masm,
}

/// Classify an assembly source by its filename extension, or `None`
/// for anything else (including every [`classify_source`] extension).
#[verus_spec(syntax =>
    ensures
        syntax == Some(AssemblySyntax::Gnu) <==> extension(path) == Some("S"@),
        syntax == Some(AssemblySyntax::Masm) <==> extension(path) == Some("asm"@),
)]
pub fn classify_assembly(path: &Utf8Path) -> Option<AssemblySyntax> {
    let ext = path.extension()?;
    if ext == "S" {
        Some(AssemblySyntax::Gnu)
    } else if ext == "asm" {
        Some(AssemblySyntax::Masm)
    } else {
        None
    }
}

verus! {

#[cfg(verus_only)]
impl vstd::std_specs::cmp::PartialEqSpecImpl for SourceLanguage {
    open spec fn obeys_eq_spec() -> bool {
        true
    }

    open spec fn eq_spec(&self, other: &Self) -> bool {
        *self == *other
    }
}

/// Pick the link-driver language for a target whose objects
/// span the supplied set of source languages.
///
/// Any C++ object in the link needs the C++ driver for its runtime.
/// A nonempty set of C objects alone uses the C driver.
///
/// An assembly-only link has no source languages. It returns
/// [`SourceLanguage::Cxx`] to select the toolchain's lead compiler,
/// which is the C compiler on a C-only toolchain.
pub fn link_driver_language(languages: &[SourceLanguage]) -> (driver: SourceLanguage)
    ensures
        driver is C <==> languages@.len() > 0 && forall|i: int|
            0 <= i < languages@.len() ==> #[trigger] languages@[i] is C,
{
    if languages.is_empty() {
        return SourceLanguage::Cxx;
    }
    for language in iter: languages
        invariant
            forall|i: int| 0 <= i < iter.index() ==> #[trigger] languages@[i] is C,
    {
        if matches!(language, SourceLanguage::Cxx) {
            return SourceLanguage::Cxx;
        }
    }
    SourceLanguage::C
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;

    #[test]
    fn classifies_c_driver_extensions_case_sensitively() {
        for file in ["foo.c", "src/lib.c", "src/window.m"] {
            assert_eq!(
                classify_source(Utf8Path::new(file)),
                Some(SourceLanguage::C)
            );
        }
        for file in ["src/window.M", "src/window.MM"] {
            assert_eq!(classify_source(Utf8Path::new(file)), None);
        }
    }

    #[test]
    fn classifies_cpp_extensions_as_cxx() {
        for ext in ["cc", "cpp", "cxx", "c++", "C", "mm"] {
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
        for path in ["file.C", "file.c.C"] {
            assert_eq!(
                classify_source(Utf8Path::new(path)),
                Some(SourceLanguage::Cxx)
            );
        }
        assert!(classify_source(&Utf8PathBuf::from("file.CPP")).is_none());
        for module in ["greet.cppm", "greet.ixx", "a/part.c++m", "a.ccm", "a.cxxm"] {
            let module = Utf8PathBuf::from(module);
            assert_eq!(classify_source(&module), Some(SourceLanguage::Cxx));
            assert!(is_module_source(&module));
        }
        assert!(!is_module_source(&Utf8PathBuf::from("greet.cpp")));
    }

    #[test]
    fn assembly_and_compilation_are_disjoint() {
        for (name, syntax) in [
            ("src/v1.2/start.S", Some(AssemblySyntax::Gnu)),
            ("src/start.asm", Some(AssemblySyntax::Masm)),
            ("src/start.s", None),
            ("src/start.ASM", None),
            ("src/.S", None),
        ] {
            let path = Utf8Path::new(name);
            assert_eq!(classify_assembly(path), syntax);
            assert_eq!(classify_source(path), None);
            assert!(!is_module_source(path));
        }
        for name in ["src/start.c", "src/start.C", "src/start.ixx"] {
            assert_eq!(classify_assembly(Utf8Path::new(name)), None);
        }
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
