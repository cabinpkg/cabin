//! Select the standard and filenames together for the manifest and file writer.

use cabin_core::SourceLanguage;
use vstd::prelude::*;

pub(super) const BINARY_MAIN_C_TEMPLATE: &str = r#"#include <stdio.h>

int main(void) {
    puts("Hello from Cabin");
    return 0;
}
"#;

/// Minimal C++ executable body emitted alongside a binary-package
/// manifest.
pub const BINARY_MAIN_CC_TEMPLATE: &str = r#"#include <iostream>

int main() {
    std::cout << "Hello from Cabin\n";
    return 0;
}
"#;

pub(super) const C_LINKAGE: &str = r#"#ifdef __cplusplus
extern "C"
#endif
"#;

pub(super) struct Template {
    pub language: SourceLanguage,
    pub standard: &'static str,
    pub source_ext: &'static str,
    pub header_ext: &'static str,
    pub header_linkage: &'static str,
    pub main: &'static str,
}

verus! {

pub(super) open spec fn is_cxx(t: Template, modules: bool) -> bool {
    &&& t.language == SourceLanguage::Cxx
    &&& t.main == BINARY_MAIN_CC_TEMPLATE
    &&& t.source_ext@ == "cc"@ && t.header_ext@ == "hpp"@
    &&& t.header_linkage@ == ""@
    &&& t.standard@ == if modules { r#"cxx-standard = "c++20""#@ } else { r#"cxx-standard = "c++17""#@ }
}

pub(super) fn cxx(modules: bool) -> (t: Template)
    ensures is_cxx(t, modules),
{
    Template {
        language: SourceLanguage::Cxx,
        standard: if modules { r#"cxx-standard = "c++20""# } else { r#"cxx-standard = "c++17""# },
        source_ext: "cc",
        header_ext: "hpp",
        header_linkage: "",
        main: BINARY_MAIN_CC_TEMPLATE,
    }
}

pub(super) open spec fn is_c(t: Template) -> bool {
    &&& t.language == SourceLanguage::C
    &&& t.main == BINARY_MAIN_C_TEMPLATE
    &&& t.source_ext@ == "c"@ && t.header_ext@ == "h"@
    &&& t.header_linkage == C_LINKAGE
    &&& t.standard@ == r#"c-standard = "c17""#@
}

pub(super) fn c() -> (t: Template)
    ensures is_c(t),
{
    Template {
        language: SourceLanguage::C,
        standard: r#"c-standard = "c17""#,
        source_ext: "c",
        header_ext: "h",
        header_linkage: C_LINKAGE,
        main: BINARY_MAIN_C_TEMPLATE,
    }
}

/// Whether a source in `language` may be the program of a new package.
pub(super) open spec fn takes(c: bool, language: SourceLanguage) -> bool {
    c ==> language == SourceLanguage::C
}

/// The first of the existing programs that the new package can build,
/// with the template for its language.  With `c`, C++ ones do not count,
/// and only a `binary` without `modules` takes one.
pub(super) fn first_program(binary: bool, modules: bool, c: bool, languages: &[SourceLanguage]) -> (first: Option<(usize, Template)>)
    ensures
        !binary || modules ==> first is None,
        binary && !modules ==> match first {
            Some((i, t)) => {
                &&& i < languages@.len()
                &&& takes(c, languages@[i as int])
                &&& forall|j: int| 0 <= j < i ==> !takes(c, #[trigger] languages@[j])
                &&& if languages@[i as int] == SourceLanguage::C { is_c(t) } else { is_cxx(t, false) }
            },
            None => forall|j: int| 0 <= j < languages@.len() ==> !takes(c, #[trigger] languages@[j]),
        },
{
    if !binary || modules {
        return None;
    }
    let mut i = 0;
    while i < languages.len()
        invariant
            binary && !modules,
            i <= languages@.len(),
            forall|j: int| 0 <= j < i ==> !takes(c, #[trigger] languages@[j]),
        decreases languages@.len() - i,
    {
        if let SourceLanguage::C = languages[i] {
            return Some((i, self::c()));
        }
        if !c {
            return Some((i, cxx(false)));
        }
        i += 1;
    }
    None
}

pub(super) fn select(c: bool, modules: bool) -> (result: Option<Template>)
    ensures
        result.is_none() == (c && modules),
        result matches Some(t) ==> if c { is_c(t) } else { is_cxx(t, modules) },
{
    if c && modules {
        None
    } else if c {
        Some(self::c())
    } else {
        Some(cxx(modules))
    }
}

/// Both the header and the definition use this signature and namespace ending.
/// Prefix C symbols so packages like `atomic-fetch` cannot define `atomic_fetch_add`.
pub(super) fn declaration(language: SourceLanguage, name: &str) -> (parts: (String, String))
    ensures
        match language {
            SourceLanguage::C => parts.0@ == "int cabin_add_"@ + name@ + "(int a, int b)"@ &&
                parts.1@.len() == 0,
            SourceLanguage::Cxx => parts.0@ == "namespace "@ + name@ + " {\n\nint add(int a, int b)"@ &&
                parts.1@ == ("\n}  // namespace "@ + name@).push('\n'),
        },
{
    match language {
        SourceLanguage::C => {
            let mut signature = "int cabin_add_".to_owned();
            signature.push_str(name);
            signature.push_str("(int a, int b)");
            (signature, String::new())
        }
        SourceLanguage::Cxx => {
            let mut signature = "namespace ".to_owned();
            signature.push_str(name);
            signature.push_str(" {\n\nint add(int a, int b)");
            let mut end = "\n}  // namespace ".to_owned();
            end.push_str(name);
            end.push('\n');
            (signature, end)
        }
    }
}

} // verus!
