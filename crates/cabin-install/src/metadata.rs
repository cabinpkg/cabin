//! What an installation writes beside a library for the build
//! systems that look one up: a `CMake` package and pkg-config files.
//! Both name every file relative to where they are found themselves,
//! so an installation works from wherever its root is moved.
//!
//! What a manifest declares reaches these files as data: each value
//! is escaped for the format it lands in, and one a format cannot
//! hold stops the installation.

use std::fmt::Write as _;

use cabin_build::LibraryExport;
use camino::{Utf8Path, Utf8PathBuf};

use crate::Error;

/// The longest line a generated pkg-config file holds.  Some
/// pkg-config programs do not read a longer line as one; this is half
/// of pkgconf's line buffer.
const MAX_PC_LINE_BYTES: usize = 32 * 1024;

/// One library an installation holds: its target's name and what the
/// build exports of it.
pub struct Library<'a> {
    pub name: &'a str,
    pub export: &'a LibraryExport,
}

impl Library<'_> {
    /// The library's own file and the files a link names after it.
    fn files(&self) -> (Option<&Utf8Path>, Vec<&Utf8Path>) {
        let libraries = self.export.libraries.iter();
        let mut files: Vec<&Utf8Path> = libraries.map(Utf8PathBuf::as_path).collect();
        let own = self.export.own_file.then(|| files.remove(0));
        (own, files)
    }

    /// The values a manifest gave, which the formats below hold as one
    /// line of text each.
    fn check(&self) -> Result<(), Error> {
        let export = self.export;
        let values = export.defines.iter().chain(&export.link_libs);
        for value in values.chain(&export.frameworks) {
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

/// The standards a library's headers need, as compile features:
/// `c_std_90` is C89, and `cxx_std_17` is `c++17`.
fn cmake_features(export: &LibraryExport) -> Vec<String> {
    let c = export.c_standard.map(|c| match c {
        cabin_core::CStandard::C89 => "c_std_90".to_owned(),
        c => format!("c_std_{}", &c.as_str()[1..]),
    });
    let cxx = export.cxx_standard;
    let cxx = cxx.map(|cxx| format!("cxx_std_{}", &cxx.as_str()[3..]));
    c.into_iter().chain(cxx).collect()
}

/// One imported target of a `<package>Config.cmake`.
fn cmake_target(config: &mut String, target: &str, kind: &str, properties: &[(&str, String)]) {
    let _ = writeln!(
        config,
        "\nif(NOT TARGET {target})\n  add_library({target} {kind} IMPORTED)\n  \
         set_target_properties({target} PROPERTIES"
    );
    for (property, value) in properties {
        let _ = writeln!(config, "    {property} {value}");
    }
    config.push_str("  )\nendif()\n");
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
    // `lib/cmake/<package>/` is three directories below the root.
    config.push_str(
        "get_filename_component(_cabin_root \"${CMAKE_CURRENT_LIST_DIR}/../../..\" ABSOLUTE)\n",
    );
    // Each file where the installation holds it.
    let in_root = |file: &Utf8Path| {
        let placed = crate::library::placed(file);
        format!(
            "${{_cabin_root}}/{}",
            cmake_list([placed]).trim_matches('"')
        )
    };
    for library in libraries {
        let export = library.export;
        let target = format!("{package}::{}", library.name);
        let (own, rest) = library.files();
        // The file a program loads, of a shared library.
        let loaded = export.shared_libraries.first().filter(|_| export.shared);
        // A shared library is built in a directory of its own, on
        // Windows with its import library.
        let shared = |file: &&Utf8Path| {
            let dirs = export.shared_libraries.iter().map(|shared| shared.parent());
            dirs.into_iter().any(|dir| dir == file.parent())
        };
        let mut properties = Vec::new();
        let kind = match (own, loaded) {
            (Some(own), Some(loaded)) => {
                properties.push(("IMPORTED_LOCATION", format!("\"{}\"", in_root(loaded))));
                // Windows links an import library and loads the DLL.
                if loaded != own {
                    properties.push(("IMPORTED_IMPLIB", format!("\"{}\"", in_root(own))));
                }
                "SHARED"
            }
            (Some(own), None) => {
                properties.push(("IMPORTED_LOCATION", format!("\"{}\"", in_root(own))));
                let language = if export.links_cxx { "CXX" } else { "C" };
                properties.push((
                    "IMPORTED_LINK_INTERFACE_LANGUAGES",
                    format!("\"{language}\""),
                ));
                "STATIC"
            }
            (None, _) => "INTERFACE",
        };
        if headers {
            properties.push((
                "INTERFACE_INCLUDE_DIRECTORIES",
                "\"${_cabin_root}/include\"".to_owned(),
            ));
        }
        if !export.defines.is_empty() {
            properties.push(("INTERFACE_COMPILE_DEFINITIONS", cmake_list(&export.defines)));
        }
        let features = cmake_features(export);
        if !features.is_empty() {
            properties.push(("INTERFACE_COMPILE_FEATURES", cmake_list(features)));
        }
        let mut files: Vec<String> = rest.iter().map(|file| in_root(file)).collect();
        // Only an imported static library tells CMake the language of
        // a link.  For a library that is not one, the first archive its
        // link names says it, as a target of its own where the link
        // names that archive.  `+` is in no Cabin target's name.
        let archive = rest.iter().position(|file| !shared(file));
        if let (true, Some(archive)) = (export.links_cxx && kind != "STATIC", archive) {
            let carrier = format!("{target}+cxx");
            let location = format!("\"{}\"", files[archive]);
            let language = ("IMPORTED_LINK_INTERFACE_LANGUAGES", "\"CXX\"".to_owned());
            let properties = [("IMPORTED_LOCATION", location), language];
            cmake_target(&mut config, &carrier, "STATIC", &properties);
            files[archive] = carrier;
        }
        let frameworks = export.frameworks.iter();
        let links: Vec<String> = files
            .into_iter()
            .chain(export.link_libs.iter().map(|lib| cmake_list([lib])))
            .chain(frameworks.map(|framework| cmake_list([format!("-framework {framework}")])))
            .map(|link| link.trim_matches('"').to_owned())
            .collect();
        if !links.is_empty() {
            properties.push((
                "INTERFACE_LINK_LIBRARIES",
                format!("\"{}\"", links.join(";")),
            ));
        }
        cmake_target(&mut config, &target, kind, &properties);
    }
    config.push_str("\nunset(_cabin_root)\n");
    config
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
/// link of a program names beside it is in `Libs`.
fn pkg_config(
    name: &str,
    version: &semver::Version,
    library: &Library<'_>,
    headers: bool,
) -> String {
    let export = library.export;
    let (own, rest) = library.files();
    let in_lib = |file: &Utf8Path| {
        let name = file.file_name().expect("a library has a file name");
        format!("${{libdir}}/{}", pc_argument(name))
    };
    let defines = export.defines.iter();
    let cflags: Vec<String> = headers
        .then(|| "-I${includedir}".to_owned())
        .into_iter()
        .chain(defines.map(|define| pc_argument(&format!("-D{define}"))))
        .collect();
    let frameworks = export.frameworks.iter();
    let private: Vec<String> = rest
        .into_iter()
        .map(in_lib)
        .chain(
            export
                .link_libs
                .iter()
                .map(|lib| pc_argument(&format!("-l{lib}"))),
        )
        .chain(frameworks.map(|framework| format!("-framework {}", pc_argument(framework))))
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
    let own: Vec<String> = own.into_iter().map(in_lib).collect();
    let (libs, private) = if export.shared {
        (own.into_iter().chain(private).collect(), Vec::new())
    } else {
        (own, private)
    };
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
            libraries: vec!["/b/libgreet.a".into(), "/b/dep/libbase.a".into()],
            include_dirs: Vec::new(),
            defines: vec!["GREETING=\"hi; you\"".to_owned(), "PLAIN".to_owned()],
            link_libs: vec!["m".to_owned()],
            frameworks: vec!["CoreFoundation".to_owned()],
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
        files(&package, &version, &[Library { name, export }], true).unwrap()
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
            pc.contains("Libs.private: ${libdir}/libbase.a -lm -framework CoreFoundation\n"),
            "{pc}"
        );
        assert!(pc.contains("Version: 1.2.3-rc.1\n"), "{pc}");
        assert!(
            cmake.contains(r#"INTERFACE_COMPILE_DEFINITIONS "GREETING=\"hi\; you\";PLAIN""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(
                r#"INTERFACE_LINK_LIBRARIES "${_cabin_root}/lib/libbase.a;m;-framework CoreFoundation""#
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

    /// pkg-config reads a line as one only up to a length, so neither
    /// one long value nor many short ones may exceed it.
    #[test]
    fn a_pkg_config_line_past_the_limit_is_refused() {
        let package = cabin_core::PackageName::new("greet").unwrap();
        let version = semver::Version::new(1, 0, 0);
        let written = |export: &LibraryExport| {
            let library = Library {
                name: "greet",
                export,
            };
            files(&package, &version, &[library], true)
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
        assert!(!files[0].1.contains("Libs: "), "{}", files[0].1);
        assert!(
            files[0]
                .1
                .contains("Libs.private: ${libdir}/libgreet.a ${libdir}/libbase.a"),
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
        let library = Library {
            name: "greet",
            export: &export,
        };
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
            let library = Library {
                name: "greet",
                export: &export,
            };
            let err = files(&package, &version, &[library], true).unwrap_err();
            assert!(err.to_string().contains("cannot be installed"), "{err}");
        }
    }
}
