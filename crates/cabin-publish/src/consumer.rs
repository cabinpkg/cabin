//! The consumer publish verification generates to test a port: a
//! package that requires the staged version, builds every target the
//! port builds by default, and links the port's libraries from the
//! consumer tests `tests/main.cc` and `tests/main.c` beside its
//! manifest.

use std::fmt::Write as _;

use cabin_core::standard_compatibility::{
    Requirement, dependency_attributes, req_of_c, req_of_cxx,
};
use cabin_core::{CStandard, CxxStandard, InterfaceRequirement, Package, StandardLevel};

use crate::PublishError;

/// The name of the generated consumer.  A published package's name has
/// a scope, so none is this one.
pub const GENERATED_CONSUMER: &str = "cabin-publish-consumer";

/// The generated consumer of a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedConsumer {
    /// Its `cabin.toml`.
    pub manifest: String,
    /// The port's targets it builds: every one the port builds by
    /// default.
    pub port_targets: Vec<String>,
    /// Its `test` targets, each with the file of the port's `tests/`
    /// it compiles.
    pub tests: Vec<(&'static str, &'static str)>,
}

/// Plan the generated consumer of `port`.  `has_test(file)` says
/// whether the port's `tests/<file>` exists, and `msvc` whether the
/// compiler speaks the MSVC dialect.
///
/// A library is tested from C++ unless it declares no C++ interface,
/// and from C when it declares that or a C interface, as the ports
/// have always been tested.  Each language compiles at C11 / C++17,
/// moved into the range its libraries' interfaces admit, and again at
/// the least level that range admits when that is lower: the port
/// claims every level from its declared minimum, so the minimum is
/// tested too.  `cl.exe` has no `/std:` flag below C11 / C++14, so on
/// the MSVC dialect that second level is at least those.  The range is
/// what the libraries declare, before resolution: a stricter
/// requirement a public dependency adds is not in it, and the build
/// refuses a consumer below that one, so such a library declares it.
///
/// # Errors
/// [`PublishError::MissingConsumerTest`] when a library needs a
/// consumer test that does not exist, and
/// [`PublishError::UnusedConsumerTest`] when one exists that no library
/// needs.
pub fn generated_consumer(
    port: &Package,
    has_test: impl Fn(&str) -> bool,
    msvc: bool,
) -> Result<GeneratedConsumer, PublishError> {
    let name = port.name.as_str();
    let defaults = port
        .features
        .expand(&port.features.default.iter().cloned().collect());
    let built: Vec<&cabin_core::Target> = port
        .targets
        .iter()
        .filter(|target| {
            target.kind.is_default_buildable()
                && target.missing_required_features(&defaults).is_empty()
        })
        .collect();
    let standards = cabin_core::resolve_language_standards(&port.language);
    let (mut c, mut cxx) = (Vec::new(), Vec::new());
    for target in built.iter().filter(|target| target.kind.is_library_like()) {
        let attributes = dependency_attributes(target, &standards, &port.language);
        let no_cxx = attributes.decl_cxx == Some(InterfaceRequirement::None);
        if !no_cxx {
            cxx.push((target.name.as_str(), req_of_cxx(&attributes)));
        }
        if no_cxx
            || matches!(
                attributes.decl_c,
                Some(InterfaceRequirement::Requirement(_))
            )
        {
            c.push((target.name.as_str(), req_of_c(&attributes)));
        }
    }

    let c_levels = levels(
        "main.c",
        "C",
        name,
        &c,
        CStandard::C11,
        msvc.then_some(CStandard::C11),
        &has_test,
    )?
    .map(|(level, lowest)| (level.level_str(), lowest.map(StandardLevel::level_str)));
    let cxx_levels = levels(
        "main.cc",
        "C++",
        name,
        &cxx,
        CxxStandard::Cxx17,
        msvc.then_some(CxxStandard::Cxx14),
        &has_test,
    )?
    .map(|(level, lowest)| (level.level_str(), lowest.map(StandardLevel::level_str)));

    let mut manifest = format!("[package]\nname = \"{GENERATED_CONSUMER}\"\nversion = \"0.0.0\"\n");
    for (target, levels) in [("c", c_levels), ("cxx", cxx_levels)] {
        if let Some((level, _)) = levels {
            let _ = writeln!(manifest, "{target}-standard = \"{level}\"");
        }
    }
    let _ = write!(
        manifest,
        "\n[dependencies]\n\"{name}\" = \"={}\"\n",
        port.version
    );
    let mut tests = Vec::new();
    let c_links: Vec<&str> = c.iter().map(|(target, _)| *target).collect();
    let cxx_links: Vec<&str> = cxx.iter().map(|(target, _)| *target).collect();
    for (target, lowest_target, source, links, levels) in [
        ("c", "c-min", "main.c", c_links, c_levels),
        ("cxx", "cxx-min", "main.cc", cxx_links, cxx_levels),
    ] {
        let Some((_, lowest)) = levels else {
            continue;
        };
        let deps: Vec<String> = links
            .iter()
            .map(|library| format!("\"{name}:{library}\""))
            .collect();
        let deps = deps.join(", ");
        let _ = write!(
            manifest,
            "\n[target.{target}]\ntype = \"test\"\nsources = [\"{source}\"]\ndeps = [{deps}]\n"
        );
        tests.push((target, source));
        if let Some(lowest) = lowest {
            let _ = write!(
                manifest,
                "\n[target.{lowest_target}]\ntype = \"test\"\nsources = [\"{source}\"]\n{target}-standard = \"{lowest}\"\ndeps = [{deps}]\n"
            );
            tests.push((lowest_target, source));
        }
    }
    Ok(GeneratedConsumer {
        manifest,
        port_targets: built
            .iter()
            .map(|target| target.name.as_str().to_owned())
            .collect(),
        tests,
    })
}

/// The levels the generated consumer compiles `tests/<file>` at for one
/// language, `None` when no library of `port` has an interface in it.
/// `links` are those libraries with what each requires of a consumer.
/// The first level is `default`, moved into what they all admit; the
/// second, when it is lower, the least level they admit that is at
/// least `floor`.  The consumer test must exist exactly when `links` is
/// not empty.
fn levels<S: StandardLevel>(
    file: &'static str,
    language: &'static str,
    port: &str,
    links: &[(&str, Requirement<S>)],
    default: S,
    floor: Option<S>,
    has_test: impl Fn(&str) -> bool,
) -> Result<Option<(S, Option<S>)>, PublishError> {
    if links.is_empty() {
        if has_test(file) {
            return Err(PublishError::UnusedConsumerTest {
                port: port.to_owned(),
                file,
                language,
            });
        }
        return Ok(None);
    }
    if !has_test(file) {
        let names: Vec<&str> = links.iter().map(|(name, _)| *name).collect();
        return Err(PublishError::MissingConsumerTest {
            port: port.to_owned(),
            file,
            language,
            libraries: names.join(", "),
        });
    }
    let joined = Requirement::join_all(
        &links
            .iter()
            .map(|(_, requirement)| *requirement)
            .collect::<Vec<_>>(),
    );
    let level = joined.lower_bound().map_or(default, |min| default.max(min));
    let level = joined.upper_bound().map_or(level, |max| level.min(max));
    // Below `level`, so below any maximum.
    let lowest = joined
        .lower_bound()
        .map(|min| floor.map_or(min, |floor| min.max(floor)))
        .filter(|lowest| *lowest < level);
    Ok(Some((level, lowest)))
}

#[cfg(test)]
mod tests {
    use cabin_core::StandardDeclaration;
    use std::assert_matches;

    use super::*;

    fn plan(interfaces: &str, present: &[&str]) -> Result<GeneratedConsumer, PublishError> {
        plan_on(interfaces, present, false)
    }

    fn plan_on(
        interfaces: &str,
        present: &[&str],
        msvc: bool,
    ) -> Result<GeneratedConsumer, PublishError> {
        let manifest = format!(
            r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
c-standard = "c11"
{interfaces}

[target.answer]
type = "library"
sources = ["src/answer.c"]

[target.tool]
type = "executable"
sources = ["src/tool.c"]
"#
        );
        let port = cabin_manifest::parse_manifest_str(&manifest)
            .unwrap()
            .package
            .unwrap();
        generated_consumer(&port, |file| present.contains(&file), msvc)
    }

    /// Each test of `consumer` with the level it compiles at.
    fn compiled_at(consumer: &GeneratedConsumer) -> Vec<(&'static str, &'static str)> {
        let generated = cabin_manifest::parse_manifest_str(&consumer.manifest)
            .unwrap()
            .package
            .unwrap();
        consumer
            .tests
            .iter()
            .map(|&(name, source)| {
                let target = generated
                    .targets
                    .iter()
                    .find(|target| target.name.as_str() == name)
                    .unwrap();
                let level = if source == "main.c" {
                    target
                        .language
                        .c_standard
                        .or(generated.language.c_standard)
                        .and_then(StandardDeclaration::value)
                        .map(StandardLevel::level_str)
                } else {
                    target
                        .language
                        .cxx_standard
                        .or(generated.language.cxx_standard)
                        .and_then(StandardDeclaration::value)
                        .map(StandardLevel::level_str)
                };
                (name, level.unwrap())
            })
            .collect()
    }

    /// A library claims every level from its declared minimum, so it is
    /// tested there as well as at the default, and never above its
    /// declared maximum.
    #[test]
    fn a_library_is_tested_at_its_declared_minimum_too() {
        let both = &["main.c", "main.cc"];
        let open = "interface-c-standard = \"c99\"\ninterface-cxx-standard = \"c++11\"";
        assert_eq!(
            compiled_at(&plan_on(open, both, false).unwrap()),
            [
                ("c", "c11"),
                ("c-min", "c99"),
                ("cxx", "c++17"),
                ("cxx-min", "c++11")
            ]
        );
        // `cl.exe` has no flag for C99 or C++11.
        assert_eq!(
            compiled_at(&plan_on(open, both, true).unwrap()),
            [("c", "c11"), ("cxx", "c++17"), ("cxx-min", "c++14")]
        );

        let bounded = r#"interface-c-standard = { min = "c89", max = "c99" }
interface-cxx-standard = { min = "c++11", max = "c++14" }"#;
        assert_eq!(
            compiled_at(&plan_on(bounded, both, false).unwrap()),
            [
                ("c", "c99"),
                ("c-min", "c89"),
                ("cxx", "c++14"),
                ("cxx-min", "c++11")
            ]
        );
        assert_eq!(
            compiled_at(&plan_on(bounded, both, true).unwrap()),
            [("c", "c99"), ("cxx", "c++14")]
        );
    }

    #[test]
    fn a_library_is_tested_from_each_language_at_a_level_its_interface_admits() {
        let consumer = plan(
            "interface-c-standard = \"c11\"\ninterface-cxx-standard = \"c++20\"",
            &["main.c", "main.cc"],
        )
        .unwrap();
        assert_eq!(consumer.port_targets, ["answer", "tool"]);
        assert_eq!(consumer.tests, [("c", "main.c"), ("cxx", "main.cc")]);
        let generated = cabin_manifest::parse_manifest_str(&consumer.manifest)
            .unwrap()
            .package
            .unwrap();
        // C11 as given; C++17 raised to the C++20 the interface requires.
        assert_eq!(
            generated.language.c_standard,
            Some(StandardDeclaration::Declared(CStandard::C11))
        );
        assert_eq!(
            generated.language.cxx_standard,
            Some(StandardDeclaration::Declared(CxxStandard::Cxx20))
        );
    }

    #[test]
    fn a_library_without_a_cxx_interface_is_tested_from_c_alone() {
        let consumer = plan(
            "interface-c-standard = \"c11\"\ninterface-cxx-standard = \"none\"",
            &["main.c"],
        )
        .unwrap();
        assert_eq!(consumer.tests, [("c", "main.c")]);
        assert_matches!(
            plan("interface-cxx-standard = \"none\"", &["main.c", "main.cc"]),
            Err(PublishError::UnusedConsumerTest {
                file: "main.cc",
                ..
            })
        );
        assert_matches!(
            plan("interface-cxx-standard = \"none\"", &[]),
            Err(PublishError::MissingConsumerTest { file: "main.c", .. })
        );
    }
}
