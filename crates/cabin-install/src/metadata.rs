//! What an installation writes beside a library for the build
//! systems that look one up: a `CMake` package and pkg-config files.
//! Both name every file relative to where they are found themselves,
//! so an installation works from wherever its root is moved.
//!
//! What a manifest declares reaches these files as data: each value
//! is escaped for the format it lands in, and one a format cannot
//! hold stops the installation.

use std::fmt::Write as _;

use cabin_build::{LibraryExport, ModuleFormat};
use camino::{Utf8Path, Utf8PathBuf};

use crate::Error;
use crate::modules::{Interface, links, requirements};

/// The longest line a generated pkg-config file holds.  Some
/// pkg-config programs do not read a longer line as one; this is half
/// of pkgconf's line buffer.
const MAX_PC_LINE_BYTES: usize = 32 * 1024;

/// One library an installation holds: its target's name and what the
/// build exports of it.
#[vstd::prelude::verus_verify]
pub struct Library<'a> {
    pub(crate) name: &'a str,
    pub(crate) export: &'a LibraryExport,
    pub(crate) modules: Vec<Interface>,
    pub(crate) includes: Vec<String>,
}

impl<'a> Library<'a> {
    #[must_use]
    pub(crate) fn new(name: &'a str, export: &'a LibraryExport) -> Self {
        Self {
            name,
            export,
            modules: Vec::new(),
            includes: Vec::new(),
        }
    }

    /// The library's own file and the files a link names after it.
    fn files(
        &self,
        files: &[links::File<'_>],
        targets: usize,
    ) -> (Option<&Utf8Path>, impl ExactSizeIterator<Item = &Utf8Path>) {
        let paths = self.export.libraries.iter().map(|p| p.as_str()).collect();
        let (own, rest) = links::split(files, targets, self.export.own_file, paths);
        (own.map(Utf8Path::new), rest.into_iter().map(Utf8Path::new))
    }

    /// The values a manifest gave, which the formats below hold as one
    /// line of text each.
    fn check(&self) -> Result<(), Error> {
        let export = self.export;
        let values = export.defines.iter().chain(&export.link_libs);
        let values = values.chain(&export.frameworks);
        for value in values.chain(&export.weak_frameworks) {
            // CMake expands `$<...>` wherever a property holds it, and
            // a `\`, a bracket, or a `#` changes where it splits a list.
            // The pkg-config programs disagree on how a `$` is written,
            // and drop a line that ends in an escaped space.
            let unheld = |c: char| c.is_control() || "$\\[]#".contains(c);
            if value.chars().any(unheld) || value.ends_with(' ') {
                return Err(Error::Unheld {
                    library: self.name.to_owned(),
                    value: cabin_core::escape_control_chars(value),
                });
            }
        }
        Ok(())
    }
}

/// The files that describe `libraries`, installed from `package` at
/// `version`, each with its path in the root.  `headers` says whether
/// the installation holds any: an `include` it does not have, a
/// `CMake` target must not name.
///
/// # Errors
/// When a library's defines or link names hold what the formats
/// cannot, or make a line of a pkg-config file longer than 32 KiB.
pub fn files(
    package: &cabin_core::PackageName,
    version: &semver::Version,
    libraries: &[Library<'_>],
    headers: bool,
) -> Result<Vec<(String, String)>, Error> {
    let package = package.base_name();
    let headers = requirements::flat_headers(libraries, headers);
    let mut files = Vec::new();
    for library in libraries {
        library.check()?;
        let name = if library.name == package {
            package.to_owned()
        } else {
            format!("{package}-{}", library.name)
        };
        let pc = pkg_config(&name, version, library, headers);
        if let Some(line) = pc.lines().find(|line| line.len() > MAX_PC_LINE_BYTES) {
            return Err(Error::LineTooLong {
                library: library.name.to_owned(),
                field: line.split(':').next().unwrap_or_default().to_owned(),
            });
        }
        files.push((format!("lib/pkgconfig/{name}.pc"), pc));
    }
    if !libraries.is_empty() {
        let dir = format!("lib/cmake/{package}");
        files.push((
            format!("{dir}/{package}Config.cmake"),
            cmake_config(package, libraries, headers),
        ));
        files.push((
            format!("{dir}/{package}ConfigVersion.cmake"),
            cmake_version(version),
        ));
    }
    Ok(files)
}

/// A `CMake` quoted argument holding `values` as one list.
fn cmake_list<S: AsRef<str>>(values: impl IntoIterator<Item = S>) -> String {
    let mut list = String::from("\"");
    for (i, value) in values.into_iter().enumerate() {
        if i > 0 {
            list.push(';');
        }
        for c in value.as_ref().chars() {
            if matches!(c, '\\' | '"' | '$' | ';') {
                list.push('\\');
            }
            list.push(c);
        }
    }
    list.push('"');
    list
}

/// The consumer and the BMI builds share headers and language requirements.
/// Source-specific definitions belong only to the BMI build.
fn compile_properties(
    properties: &mut Vec<(&'static str, String)>,
    target: &str,
    library: &Library<'_>,
    modules: Option<&[Interface]>,
    headers: bool,
) {
    let export = library.export;
    if headers || !library.includes.is_empty() {
        let includes = library
            .includes
            .iter()
            .map(String::as_str)
            .chain(headers.then_some("include"));
        properties.extend(requirements::consumer_properties(
            target,
            "INTERFACE_INCLUDE_DIRECTORIES",
            "_CABIN_CONSUMER_INCLUDES",
            cmake_includes(includes),
            modules,
        ));
    }
    if !export.defines.is_empty() {
        properties.extend(requirements::consumer_properties(
            target,
            "INTERFACE_COMPILE_DEFINITIONS",
            "_CABIN_CONSUMER_DEFINITIONS",
            cmake_list(&export.defines),
            modules,
        ));
    }
    // `c_std_90` is C89, and `cxx_std_17` is `c++17`.
    let c = export.c_standard.map(|c| match c {
        cabin_core::CStandard::C89 => "c_std_90".to_owned(),
        c => format!("c_std_{}", &c.as_str()[1..]),
    });
    let cxx = requirements::standard(export.cxx_standard, modules.unwrap_or_default());
    let cxx = cxx.map(|cxx| format!("cxx_std_{}", &cxx.as_str()[3..]));
    if c.is_some() || cxx.is_some() {
        let features = cmake_list(c.into_iter().chain(cxx));
        if modules.is_some() {
            properties.push(("IMPORTED_CXX_MODULES_COMPILE_FEATURES", features.clone()));
        }
        properties.push(("INTERFACE_COMPILE_FEATURES", features));
    }
}

/// One imported target of a `<package>Config.cmake`.
fn cmake_target(
    config: &mut String,
    target: &str,
    kind: &str,
    properties: &[(&str, String)],
    modules: Option<&[Interface]>,
) {
    let _ = writeln!(
        config,
        "\nif(NOT TARGET {target})\n  add_library({target} {kind} IMPORTED)\n  \
         set_target_properties({target} PROPERTIES"
    );
    for (property, value) in properties {
        let _ = writeln!(config, "    {property} {value}");
    }
    config.push_str("  )\n");
    if let Some(modules) = modules {
        cmake_modules(config, target, modules);
    }
    config.push_str("endif()\n");
}

fn cmake_includes<'a>(dirs: impl Iterator<Item = &'a str>) -> String {
    let paths = dirs
        .map(|dir| format!("${{_cabin_root}}/{dir}"))
        .collect::<Vec<_>>();
    format!("\"{}\"", paths.join(";"))
}

/// An imported file set lets `CMake` compile just the BMI for each
/// consuming configuration. The object is already in the library.
fn cmake_modules(config: &mut String, target: &str, modules: &[Interface]) {
    let _ = writeln!(
        config,
        "  target_sources({target} INTERFACE FILE_SET CXX_MODULES\n    BASE_DIRS \"${{_cabin_root}}/lib/cabin/modules\" FILES"
    );
    for module in modules {
        let _ = writeln!(config, "    \"${{_cabin_root}}/{}\"", module.path);
    }
    let _ = writeln!(
        config,
        "  )\n  set_property(TARGET {target} PROPERTY PROJECT_LABEL {target})\n  \
         set_property(TARGET {target} PROPERTY IMPORTED_CXX_MODULES_NOCONFIG"
    );
    for module in modules {
        let _ = writeln!(
            config,
            "    \"{}=${{_cabin_root}}/{}\"",
            module.name, module.path
        );
    }
    config.push_str("  )\n");
    // CMake before 4.5 compiles the BMI with the C runtime of this target,
    // which an imported one does not take from the variable by itself.
    if matches!(modules, [m, ..] if matches!(m.compiler, ModuleFormat::Msvc | ModuleFormat::ClangCl))
    {
        let _ = writeln!(
            config,
            "  if(DEFINED CMAKE_MSVC_RUNTIME_LIBRARY)\n    \
             set_property(TARGET {target} PROPERTY MSVC_RUNTIME_LIBRARY \"${{CMAKE_MSVC_RUNTIME_LIBRARY}}\")\n  \
             endif()"
        );
    }
    for module in modules {
        let _ = writeln!(
            config,
            "  set_source_files_properties(\"${{_cabin_root}}/{}\" PROPERTIES COMPILE_OPTIONS {})",
            module.path,
            cmake_list(&module.options)
        );
        if !module.includes.is_empty() {
            let _ = writeln!(
                config,
                "  set_source_files_properties(\"${{_cabin_root}}/{}\" PROPERTIES INCLUDE_DIRECTORIES {})",
                module.path,
                cmake_includes(module.includes.iter().map(String::as_str))
            );
        }
    }
}

fn cmake_module_tools(config: &mut String, package: &str, format: ModuleFormat) {
    // CMake's own requirements for scanning with each compiler, which a
    // proof could only repeat. It calls `clang-cl` "Clang" with the
    // command line of MSVC.
    let (cmake, id, version, driver, name) = match format {
        ModuleFormat::Gcc => ("3.28", "GNU", "14", "GNU", "GCC 14"),
        ModuleFormat::Clang => ("3.28", "Clang", "16", "GNU", "LLVM Clang 16"),
        ModuleFormat::Msvc => ("3.28", "MSVC", "19.34", "MSVC", "MSVC 19.34"),
        ModuleFormat::ClangCl => ("4.4", "Clang", "19.1", "MSVC", "clang-cl 19.1"),
    };
    let scanner = if id == "Clang" {
        "\n   OR NOT CMAKE_CXX_COMPILER_CLANG_SCAN_DEPS"
    } else {
        ""
    };
    let also = if id == "Clang" {
        " It requires clang-scan-deps."
    } else {
        ""
    };
    let _ = writeln!(
        config,
        r#"if(CMAKE_VERSION VERSION_LESS {cmake} OR NOT CMAKE_GENERATOR MATCHES "^Ninja( Multi-Config)?$"
   OR NOT CMAKE_CXX_COMPILER_ID STREQUAL "{id}" OR CMAKE_CXX_COMPILER_VERSION VERSION_LESS {version}
   OR NOT CMAKE_CXX_COMPILER_FRONTEND_VARIANT STREQUAL "{driver}"{scanner})
  set({package}_FOUND FALSE)
  set({package}_NOT_FOUND_MESSAGE "{package} exports C++ modules. Use CMake {cmake} or newer, Ninja or Ninja Multi-Config, and {name} or newer with module scanning enabled.{also}")
  return()
endif()
cmake_policy(GET CMP0155 _cabin_scan)
if((DEFINED CMAKE_CXX_SCAN_FOR_MODULES AND NOT CMAKE_CXX_SCAN_FOR_MODULES)
   OR (NOT CMAKE_CXX_SCAN_FOR_MODULES AND NOT _cabin_scan STREQUAL "NEW"))
  set({package}_FOUND FALSE)
  set({package}_NOT_FOUND_MESSAGE "Enable C++ module scanning with cmake_minimum_required(VERSION 3.28) or CMAKE_CXX_SCAN_FOR_MODULES=ON.")
  return()
endif()
unset(_cabin_scan)"#
    );
}

fn in_root(file: &Utf8Path) -> String {
    let placed = crate::library::placed(file);
    format!(
        "${{_cabin_root}}/{}",
        cmake_list([placed]).trim_matches('"')
    )
}

fn file_properties(
    own: Option<&Utf8Path>,
    loaded: Option<&Utf8Path>,
    links_cxx: bool,
    modular_package: bool,
) -> (&'static str, Vec<(&'static str, String)>) {
    let (location_property, mut properties) = requirements::initial_properties(modular_package);
    let kind = match (own, loaded) {
        (Some(own), Some(loaded)) => {
            properties.push((location_property, format!("\"{}\"", in_root(loaded))));
            // Windows links an import library and loads the DLL.
            if loaded != own {
                properties.push(("IMPORTED_IMPLIB", format!("\"{}\"", in_root(own))));
            }
            "SHARED"
        }
        (Some(own), None) => {
            properties.push((location_property, format!("\"{}\"", in_root(own))));
            let language = if links_cxx { "CXX" } else { "C" };
            properties.push((
                "IMPORTED_LINK_INTERFACE_LANGUAGES",
                format!("\"{language}\""),
            ));
            "STATIC"
        }
        (None, _) => "INTERFACE",
    };
    (kind, properties)
}

/// A module target can share a file even with an ordinary library
/// target. Keep each target's link order and language requirements.
fn link_files<'a>(libraries: &[Library<'a>]) -> Vec<links::File<'a>> {
    let mut paths = Vec::new();
    for (target, lib) in libraries.iter().enumerate() {
        let modular = requirements::configuration(&lib.modules).is_some();
        for file in &lib.export.libraries {
            paths.push(links::File {
                path: file.as_str(),
                target,
                modular,
                links_cxx: lib.export.links_cxx,
            });
        }
    }
    paths
}

/// `<package>Config.cmake`: one imported target `<package>::<name>`
/// for each library, carrying what its dependents compile and link
/// with.
fn cmake_config(package: &str, libraries: &[Library<'_>], headers: bool) -> String {
    let mut config = String::from("# Written by `cabin install`.\n");
    // Without the language CMake links a program as C, and the link
    // fails on the C++ runtime's names.
    if libraries.iter().any(|library| library.export.links_cxx) {
        let _ = write!(
            config,
            "if(NOT CMAKE_CXX_COMPILER_LOADED)\n  \
             set({package}_FOUND FALSE)\n  \
             set({package}_NOT_FOUND_MESSAGE \"{package} links C++ code: name CXX in project() \
             or call enable_language(CXX)\")\n  \
             return()\n\
             endif()\n"
        );
    }
    let compiler = requirements::compiler(libraries);
    let paths = if let Some(compiler) = compiler {
        cmake_module_tools(&mut config, package, compiler);
        link_files(libraries)
    } else {
        Vec::new()
    };
    // `lib/cmake/<package>/` is three directories below the root.
    config.push_str(
        "get_filename_component(_cabin_root \"${CMAKE_CURRENT_LIST_DIR}/../../..\" ABSOLUTE)\n",
    );
    for (index, library) in libraries.iter().enumerate() {
        let export = library.export;
        let target = format!("{package}::{}", library.name);
        let (own, rest) = library.files(&paths, libraries.len());
        let modules = requirements::configuration(&library.modules);
        let common = |id: usize| format!("{package}::+link{id}");
        let loaded = export.shared_libraries.first().filter(|_| export.shared);
        let (kind, mut properties) = file_properties(
            own,
            loaded.map(Utf8PathBuf::as_path),
            export.links_cxx,
            compiler.is_some(),
        );
        compile_properties(&mut properties, &target, library, modules, headers);
        // Only an imported static library tells CMake the link language.
        // For other targets, use their first separate archive. `+` is in no Cabin name.
        let mut pending = export.links_cxx && kind != "STATIC";
        let mut files = Vec::with_capacity(rest.len());
        for file in rest {
            // A shared library has its own directory, on Windows
            // alongside its import library.
            let loaded = export
                .shared_libraries
                .iter()
                .find(|shared| shared.parent() == file.parent())
                .map(Utf8PathBuf::as_path);
            let link = links::link(
                &paths,
                file.as_str(),
                index,
                libraries.len(),
                loaded.is_some(),
                &mut pending,
            );
            files.push(match link {
                links::Link::Path => in_root(file),
                links::Link::Reuse(id) => common(id),
                links::Link::Declare { id, cxx, after } => {
                    let name = id.map_or_else(|| format!("{target}+cxx"), common);
                    let (kind, mut properties) =
                        file_properties(Some(file), loaded, cxx, compiler.is_some());
                    if !after.is_empty() {
                        properties.push((
                            "INTERFACE_LINK_LIBRARIES",
                            cmake_list(after.into_iter().map(common)),
                        ));
                    }
                    cmake_target(&mut config, &name, kind, &properties, None);
                    name
                }
            });
        }
        let links: Vec<String> = files
            .into_iter()
            .chain(export.link_libs.iter().map(|lib| cmake_list([lib])))
            .chain(framework_options(export).map(|option| cmake_list([option])))
            .chain(export.objective_c.map(str::to_owned))
            .map(|link| link.trim_matches('"').to_owned())
            .collect();
        if !links.is_empty() {
            properties.push((
                "INTERFACE_LINK_LIBRARIES",
                format!("\"{}\"", links.join(";")),
            ));
        }
        cmake_target(&mut config, &target, kind, &properties, modules);
    }
    config.push_str("\nunset(_cabin_root)\n");
    config
}

/// The options that name the frameworks of a link, whose names need no
/// quoting ([`cabin_core::ProfileFlags::validate`]).  A weak one is a
/// single argument: pkgconf knows that `-framework` takes a value, but of
/// two `-weak_framework` options in `Libs` it can drop the first, as a
/// repeated flag.
///
/// Verus has no model of `format!`, nor of pkg-config.
/// `values_are_escaped_for_each_format` covers the options in both files,
/// `pkg_config_keeps_every_weak_framework` what a real one makes of them.
fn framework_options(export: &LibraryExport) -> impl Iterator<Item = String> {
    let needed = export.frameworks.iter();
    let weak = export.weak_frameworks.iter();
    let needed = needed.map(|name| format!("-framework {name}"));
    needed.chain(weak.map(|name| format!("-Wl,-weak_framework,{name}")))
}

/// `<package>ConfigVersion.cmake`: `find_package` accepts the
/// installation for a requested version it is not older than and
/// shares its first number with, and not past the end of a range.
fn cmake_version(version: &semver::Version) -> String {
    let semver::Version {
        major,
        minor,
        patch,
        pre,
        ..
    } = version;
    // CMake's numbers have no place for a pre-release, which is older
    // than the release they name: below a requested version of those
    // numbers, and below a range that ends before it.
    let (older, past_end) = if pre.is_empty() {
        ("VERSION_LESS", "VERSION_EQUAL")
    } else {
        ("VERSION_LESS_EQUAL", "VERSION_GREATER")
    };
    format!(
        "# Written by `cabin install`.\n\
         set(PACKAGE_VERSION \"{major}.{minor}.{patch}\")\n\
         if(PACKAGE_VERSION {older} PACKAGE_FIND_VERSION)\n  \
         set(PACKAGE_VERSION_COMPATIBLE FALSE)\n\
         elseif(NOT PACKAGE_FIND_VERSION_MAJOR STREQUAL \"{major}\")\n  \
         set(PACKAGE_VERSION_COMPATIBLE FALSE)\n\
         elseif(PACKAGE_FIND_VERSION_RANGE AND (PACKAGE_VERSION VERSION_GREATER PACKAGE_FIND_VERSION_MAX\n    \
         OR (PACKAGE_FIND_VERSION_RANGE_MAX STREQUAL \"EXCLUDE\"\n      \
         AND PACKAGE_VERSION {past_end} PACKAGE_FIND_VERSION_MAX)))\n  \
         set(PACKAGE_VERSION_COMPATIBLE FALSE)\n\
         else()\n  \
         set(PACKAGE_VERSION_COMPATIBLE TRUE)\n  \
         if(PACKAGE_FIND_VERSION STREQUAL PACKAGE_VERSION)\n    \
         set(PACKAGE_VERSION_EXACT TRUE)\n  \
         endif()\n\
         endif()\n"
    )
}

/// One argument of a pkg-config `Cflags` or `Libs` line, which
/// pkg-config splits and unquotes as a shell does, after expanding
/// `${variable}`.
fn pc_argument(argument: &str) -> String {
    let mut escaped = String::new();
    for c in argument.chars() {
        match c {
            c if c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c) => escaped.push(c),
            c => {
                escaped.push('\\');
                escaped.push(c);
            }
        }
    }
    escaped
}

/// `<name>.pc`.  `Libs` names an archive alone: what it links, a
/// program needs only for a static link, which `pkg-config --static`
/// asks for and every link with an archive is.  A link with a shared
/// library names nothing the library itself has linked, so all the
/// link of a program names beside it is in `Libs`.  So is what a
/// header-only library links: that code is compiled into the program.
fn pkg_config(
    name: &str,
    version: &semver::Version,
    library: &Library<'_>,
    headers: bool,
) -> String {
    let export = library.export;
    let (own, rest) = library.files(&[], 1);
    let in_lib = |file: &Utf8Path| {
        let name = file.file_name().expect("a library has a file name");
        format!("${{libdir}}/{}", pc_argument(name))
    };
    let defines = export.defines.iter();
    let cflags: Vec<String> = library
        .includes
        .iter()
        .map(|dir| format!("-I${{prefix}}/{}", pc_argument(dir)))
        .chain(headers.then(|| "-I${includedir}".to_owned()))
        .chain(defines.map(|define| pc_argument(&format!("-D{define}"))))
        .collect();
    let rest: Vec<String> = rest
        .map(in_lib)
        .chain(
            export
                .link_libs
                .iter()
                .map(|lib| pc_argument(&format!("-l{lib}"))),
        )
        .chain(framework_options(export))
        .chain(export.objective_c.map(str::to_owned))
        .collect();
    let mut pc = format!(
        "# Written by `cabin install`.\n\
         prefix=${{pcfiledir}}/../..\n\
         libdir=${{prefix}}/lib\n\
         includedir=${{prefix}}/include\n\n\
         Name: {name}\n\
         Description: The {} library, installed by Cabin\n\
         Version: {version}\n\
         Cflags: {}\n",
        library.name,
        cflags.join(" ")
    );
    let (libs, private) = links::pkg_config_lines(own.map(in_lib), rest, export.shared);
    if !libs.is_empty() {
        let _ = writeln!(pc, "Libs: {}", libs.join(" "));
    }
    if !private.is_empty() {
        let _ = writeln!(pc, "Libs.private: {}", private.join(" "));
    }
    pc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export() -> LibraryExport {
        LibraryExport {
            own_file: true,
            modules: Vec::new(),
            libraries: vec!["/b/libgreet.a".into(), "/b/dep/libbase.a".into()],
            include_dirs: Vec::new(),
            defines: vec!["GREETING=\"hi; you\"".to_owned(), "PLAIN".to_owned()],
            link_libs: vec!["m".to_owned()],
            frameworks: vec!["CoreFoundation".to_owned()],
            weak_frameworks: vec!["CoreHaptics".to_owned(), "Metal".to_owned()],
            objective_c: Some("-Wl,-ObjC"),
            c_standard: Some(cabin_core::CStandard::C11),
            cxx_standard: None,
            links_cxx: true,
            shared_libraries: Vec::new(),
            shared: false,
        }
    }

    fn written(name: &str, export: &LibraryExport) -> Vec<(String, String)> {
        let package = cabin_core::PackageName::new("acme/greet").unwrap();
        let version = semver::Version::parse("1.2.3-rc.1").unwrap();
        files(&package, &version, &[Library::new(name, export)], true).unwrap()
    }

    /// A manifest's values are data in both files, whatever they hold.
    #[test]
    fn values_are_escaped_for_each_format() {
        let files = written("greet", &export());
        let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "lib/pkgconfig/greet.pc",
                "lib/cmake/greet/greetConfig.cmake",
                "lib/cmake/greet/greetConfigVersion.cmake",
            ]
        );
        let (pc, cmake) = (&files[0].1, &files[1].1);
        assert!(
            pc.contains(r#"Cflags: -I${includedir} -DGREETING=\"hi\;\ you\" -DPLAIN"#),
            "{pc}"
        );
        assert!(pc.contains("Libs: ${libdir}/libgreet.a\n"), "{pc}");
        assert!(
            pc.contains(
                "Libs.private: ${libdir}/libbase.a -lm -framework CoreFoundation \
                 -Wl,-weak_framework,CoreHaptics -Wl,-weak_framework,Metal -Wl,-ObjC\n"
            ),
            "{pc}"
        );
        assert!(pc.contains("Version: 1.2.3-rc.1\n"), "{pc}");
        assert!(
            cmake.contains(r#"INTERFACE_COMPILE_DEFINITIONS "GREETING=\"hi\; you\";PLAIN""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(
                r#"INTERFACE_LINK_LIBRARIES "${_cabin_root}/lib/libbase.a;m;-framework CoreFoundation;-Wl,-weak_framework,CoreHaptics;-Wl,-weak_framework,Metal;-Wl,-ObjC""#
            ),
            "{cmake}"
        );
        assert!(
            cmake.contains("add_library(greet::greet STATIC IMPORTED)"),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"IMPORTED_LINK_INTERFACE_LANGUAGES "CXX""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"INTERFACE_COMPILE_FEATURES "c_std_11""#),
            "{cmake}"
        );
        // The pre-release `1.2.3-rc.1` does not stand for `1.2.3`.
        assert!(
            files[2].1.contains(
                "set(PACKAGE_VERSION \"1.2.3\")\nif(PACKAGE_VERSION VERSION_LESS_EQUAL PACKAGE_FIND_VERSION)"
            ),
            "{}",
            files[2].1
        );
    }

    /// With this `Libs`, pkgconf takes a second `-weak_framework` option for
    /// a repeated flag.
    #[cfg(unix)]
    #[test]
    fn pkg_config_keeps_every_weak_framework() {
        use assert_fs::prelude::*;

        let mut export = export();
        export.own_file = false;
        export.frameworks.clear();
        let root = assert_fs::TempDir::new().unwrap();
        let (path, text) = &written("headers", &export)[0];
        root.child(path).write_str(text).unwrap();
        let asked = std::process::Command::new("pkg-config")
            .args(["--libs", "greet-headers"])
            .env("PKG_CONFIG_PATH", root.path().join("lib/pkgconfig"))
            .output();
        let Ok(answer) = asked else {
            eprintln!("skipping: pkg-config is not on PATH");
            return;
        };
        let flags = String::from_utf8_lossy(&answer.stdout);
        let expected = "-Wl,-weak_framework,CoreHaptics -Wl,-weak_framework,Metal";
        assert!(flags.contains(expected), "{answer:?}");
    }

    /// pkg-config reads a line as one only up to a length, so neither
    /// one long value nor many short ones may exceed it.
    #[test]
    fn a_pkg_config_line_past_the_limit_is_refused() {
        let package = cabin_core::PackageName::new("greet").unwrap();
        let version = semver::Version::new(1, 0, 0);
        let written = |export: &LibraryExport| {
            files(&package, &version, &[Library::new("greet", export)], true)
        };
        let refused = |export: &LibraryExport| match written(export) {
            Err(Error::LineTooLong { field, .. }) => field,
            other => panic!("{other:?}"),
        };
        let long = "a".repeat(1000);

        let mut one = export();
        one.defines = vec![format!("A={}", "a".repeat(MAX_PC_LINE_BYTES))];
        assert_eq!(refused(&one), "Cflags");
        let mut many = export();
        many.defines = (0..40).map(|i| format!("A{i}={long}")).collect();
        assert_eq!(refused(&many), "Cflags");
        many.defines.truncate(30);
        written(&many).unwrap();
        let mut links = export();
        links.link_libs = vec![long; 40];
        assert_eq!(refused(&links), "Libs.private");
    }

    /// A header-only library has no file of its own: every library
    /// file is one its users link, and the first of them carries the
    /// language of that link to `CMake`.
    #[test]
    fn a_header_only_library_links_what_it_depends_on() {
        let mut export = export();
        export.own_file = false;
        let files = written("headers", &export);
        assert_eq!(files[0].0, "lib/pkgconfig/greet-headers.pc");
        // `pkg-config --libs` gives it all, without `--static`.
        assert!(!files[0].1.contains("Libs.private: "), "{}", files[0].1);
        assert!(
            files[0].1.contains(
                "Libs: ${libdir}/libgreet.a ${libdir}/libbase.a -lm -framework CoreFoundation"
            ),
            "{}",
            files[0].1
        );
        // The first archive of its link says the link's language.
        let cmake = &files[1].1;
        assert!(
            cmake.contains("add_library(greet::headers INTERFACE IMPORTED)")
                && cmake.contains("add_library(greet::headers+cxx STATIC IMPORTED)"),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"IMPORTED_LOCATION "${_cabin_root}/lib/libgreet.a""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(
                r#"INTERFACE_LINK_LIBRARIES "greet::headers+cxx;${_cabin_root}/lib/libbase.a;m;"#
            ),
            "{cmake}"
        );
    }

    /// Nothing names an `include` the installation does not hold:
    /// `CMake` refuses a target whose include directory is missing.
    #[test]
    fn a_library_without_headers_names_no_include_directory() {
        let mut export = export();
        export.libraries.clear();
        export.own_file = false;
        let package = cabin_core::PackageName::new("greet").unwrap();
        let version = semver::Version::new(1, 0, 0);
        let library = Library::new("greet", &export);
        let files = files(&package, &version, &[library], false).unwrap();
        assert!(!files[0].1.contains("-I"), "{}", files[0].1);
        let cmake = &files[1].1;
        assert!(
            cmake.contains("add_library(greet::greet INTERFACE IMPORTED)"),
            "{cmake}"
        );
        assert!(!cmake.contains("INCLUDE_DIRECTORIES"), "{cmake}");
    }

    /// A shared library is one file where a link loads what it names,
    /// and two on Windows; what it has linked, its users do not link.
    #[test]
    fn a_shared_library_is_loaded_from_where_its_platform_looks() {
        let mut export = export();
        export.shared = true;
        export.libraries = vec!["/b/.shared/greet/libgreet.so".into(), "/b/libbase.a".into()];
        export.shared_libraries = vec!["/b/.shared/greet/libgreet.so".into()];
        let files = written("greet", &export);
        let (pc, cmake) = (&files[0].1, &files[1].1);
        assert!(
            pc.contains("Libs: ${libdir}/libgreet.so ${libdir}/libbase.a -lm"),
            "{pc}"
        );
        assert!(!pc.contains("Libs.private"), "{pc}");
        assert!(
            cmake.contains("add_library(greet::greet SHARED IMPORTED)"),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"IMPORTED_LOCATION "${_cabin_root}/lib/libgreet.so""#),
            "{cmake}"
        );
        assert!(!cmake.contains("IMPORTED_IMPLIB"), "{cmake}");
        // The archive a link with it names carries the link's
        // language, which a shared library's target cannot.
        assert!(
            cmake.contains("add_library(greet::greet+cxx STATIC IMPORTED)")
                && cmake.contains(r#"INTERFACE_LINK_LIBRARIES "greet::greet+cxx;m;"#),
            "{cmake}"
        );

        export.libraries[0] = "/b/.shared/greet/greet.lib".into();
        export.shared_libraries = vec!["/b/.shared/greet/greet.dll".into()];
        let cmake = &written("greet", &export)[1].1;
        assert!(
            cmake.contains(r#"IMPORTED_LOCATION "${_cabin_root}/bin/greet.dll""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"IMPORTED_IMPLIB "${_cabin_root}/lib/greet.lib""#),
            "{cmake}"
        );

        // A header-only library over it keeps the order of its link:
        // the shared library, then the archive.
        export.shared = false;
        export.own_file = false;
        let cmake = &written("headers", &export)[1].1;
        assert!(
            cmake.contains(r#"IMPORTED_LOCATION "${_cabin_root}/lib/libbase.a""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(
                r#"INTERFACE_LINK_LIBRARIES "${_cabin_root}/lib/greet.lib;greet::headers+cxx;m;"#
            ),
            "{cmake}"
        );
    }

    #[test]
    fn a_value_no_format_holds_is_refused() {
        for define in [
            "A=$<TARGET_FILE:x>",
            "A=1\nLibs: -levil",
            r"A=\",
            "A=[",
            "A=]",
            "A=#",
            "A=$HOME",
            "A=b ",
        ] {
            let mut export = export();
            export.defines = vec![define.to_owned()];
            let package = cabin_core::PackageName::new("greet").unwrap();
            let version = semver::Version::new(1, 0, 0);
            let library = Library::new("greet", &export);
            let err = files(&package, &version, &[library], true).unwrap_err();
            assert!(err.to_string().contains("cannot be installed"), "{err}");
        }
    }
}
