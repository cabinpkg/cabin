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

use crate::Error;

/// One library an installation holds: its target's name and what the
/// build exports of it.
pub struct Library<'a> {
    pub name: &'a str,
    pub export: &'a LibraryExport,
}

impl Library<'_> {
    /// The library's own file and the files a link names after it,
    /// each by its name in `lib/`.
    fn files(&self) -> (Option<&str>, Vec<&str>) {
        let libraries = self.export.libraries.iter();
        let mut names: Vec<&str> = libraries
            .map(|file| file.file_name().expect("a library has a file name"))
            .collect();
        let own = self.export.own_file.then(|| names.remove(0));
        (own, names)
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
/// cannot.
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
        files.push((
            format!("lib/pkgconfig/{name}.pc"),
            pkg_config(&name, version, library, headers),
        ));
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
    let in_lib = |file: &str| {
        format!(
            "${{_cabin_root}}/lib/{}",
            cmake_list([file]).trim_matches('"')
        )
    };
    for library in libraries {
        let export = library.export;
        let target = format!("{package}::{}", library.name);
        let (own, mut rest) = library.files();
        // Only an imported static library tells CMake the language of
        // a link, so a library without a file of its own is declared
        // as the first one it links.
        let own = own.or_else(|| (!rest.is_empty()).then(|| rest.remove(0)));
        let kind = if own.is_some() { "STATIC" } else { "INTERFACE" };
        let mut properties = Vec::new();
        if let Some(own) = own {
            properties.push(("IMPORTED_LOCATION", format!("\"{}\"", in_lib(own))));
            let language = if export.links_cxx { "CXX" } else { "C" };
            properties.push((
                "IMPORTED_LINK_INTERFACE_LANGUAGES",
                format!("\"{language}\""),
            ));
        }
        if headers {
            properties.push((
                "INTERFACE_INCLUDE_DIRECTORIES",
                "\"${_cabin_root}/include\"".to_owned(),
            ));
        }
        if !export.defines.is_empty() {
            properties.push(("INTERFACE_COMPILE_DEFINITIONS", cmake_list(&export.defines)));
        }
        // CMake's names: `c_std_90` is C89, and `cxx_std_17` is `c++17`.
        let c = export.c_standard.map(|c| match c {
            cabin_core::CStandard::C89 => "c_std_90".to_owned(),
            c => format!("c_std_{}", &c.as_str()[1..]),
        });
        let cxx = export.cxx_standard;
        let cxx = cxx.map(|cxx| format!("cxx_std_{}", &cxx.as_str()[3..]));
        let features: Vec<String> = c.into_iter().chain(cxx).collect();
        if !features.is_empty() {
            properties.push(("INTERFACE_COMPILE_FEATURES", cmake_list(features)));
        }
        let frameworks = export.frameworks.iter();
        let links: Vec<String> = rest
            .into_iter()
            .map(in_lib)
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

/// `<name>.pc`.  `Libs` names the library alone: what it links, a
/// program needs only for a static link, which `pkg-config --static`
/// asks for and every link with an archive is.
fn pkg_config(
    name: &str,
    version: &semver::Version,
    library: &Library<'_>,
    headers: bool,
) -> String {
    let export = library.export;
    let (own, rest) = library.files();
    let in_lib = |file: &str| format!("${{libdir}}/{}", pc_argument(file));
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
    if let Some(own) = own {
        let _ = writeln!(pc, "Libs: {}", in_lib(own));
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

    /// `find_package` takes a pre-release for older than the release
    /// of its numbers, as `cabin` does, at either end of a range.
    #[test]
    fn a_pre_release_is_older_than_the_release_it_names() {
        if std::process::Command::new("cmake")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: cmake is not on PATH");
            return;
        }
        let dir = assert_fs::TempDir::new().unwrap();
        let found = |installed: &str, requested: &str| {
            let file = dir.path().join("version.cmake");
            let installed = semver::Version::parse(installed).unwrap();
            std::fs::write(&file, cmake_version(&installed)).unwrap();
            let (min, max, range_max) = match requested.split_once("...") {
                Some((min, max)) => match max.strip_prefix('<') {
                    Some(max) => (min, max, "EXCLUDE"),
                    None => (min, max, "INCLUDE"),
                },
                None => (requested, "", ""),
            };
            let script = dir.path().join("find.cmake");
            std::fs::write(
                &script,
                format!(
                    "set(PACKAGE_FIND_VERSION {min})\n\
                     string(REGEX MATCH \"^[0-9]+\" PACKAGE_FIND_VERSION_MAJOR {min})\n\
                     set(PACKAGE_FIND_VERSION_RANGE \"{range}\")\n\
                     set(PACKAGE_FIND_VERSION_MAX \"{max}\")\n\
                     set(PACKAGE_FIND_VERSION_RANGE_MAX \"{range_max}\")\n\
                     include(\"{}\")\n\
                     message(\"${{PACKAGE_VERSION_COMPATIBLE}}\")\n",
                    file.to_string_lossy().replace('\\', "/"),
                    range = if max.is_empty() { "" } else { requested },
                ),
            )
            .unwrap();
            let out = std::process::Command::new("cmake")
                .arg("-P")
                .arg(&script)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stderr).unwrap().trim() == "TRUE"
        };
        assert!(found("1.2.3-rc.1", "1.0...<1.2.3"));
        assert!(found("1.2.3-rc.1", "1.0...1.2.3"));
        assert!(!found("1.2.3-rc.1", "1.0...<1.2.2"));
        assert!(!found("1.2.3-rc.1", "1.2.3"));
        assert!(found("1.2.3", "1.0...1.2.3"));
        assert!(!found("1.2.3", "1.0...<1.2.3"));
        assert!(found("1.2.3", "1.2.3"));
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
        let cmake = &files[1].1;
        assert!(
            cmake.contains("add_library(greet::headers STATIC IMPORTED)"),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"IMPORTED_LOCATION "${_cabin_root}/lib/libgreet.a""#),
            "{cmake}"
        );
        assert!(
            cmake.contains(r#"INTERFACE_LINK_LIBRARIES "${_cabin_root}/lib/libbase.a;m;"#),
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
