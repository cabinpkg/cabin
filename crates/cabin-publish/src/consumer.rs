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
    )?;
    let cxx_levels = levels(
        "main.cc",
        "C++",
        name,
        &cxx,
        CxxStandard::Cxx17,
        msvc.then_some(CxxStandard::Cxx14),
        &has_test,
    )?;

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
) -> Result<Option<(&'static str, Option<&'static str>)>, PublishError> {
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
    Ok(Some((
        level.level_str(),
        lowest.map(StandardLevel::level_str),
    )))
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

    fn package(manifest: &str) -> Package {
        let parsed = cabin_manifest::parse_manifest_str(manifest).unwrap();
        parsed.package.unwrap()
    }

    /// The consumer, read back, of a port with `targets`.
    fn consumer_of(targets: &str) -> (GeneratedConsumer, Package) {
        let port = package(&format!(
            r#"[package]
name = "cabin-ports/answer"
version = "1.2.3"
c-standard = "c11"
cxx-standard = "c++20"

[features]
default = ["on"]
on = ["deeper"]
deeper = []
off = []
{targets}"#
        ));
        // A test in C is for a library with an interface in C.
        let has_c = targets.contains("interface-c-");
        let has_test = |file: &str| file == "main.cc" || file == "main.c" && has_c;
        let consumer = generated_consumer(&port, has_test, false).unwrap();
        let generated = package(&consumer.manifest);
        (consumer, generated)
    }

    fn library(name: &str, rest: &str) -> String {
        format!("\n[target.{name}]\ntype = \"library\"\nsources = [\"{name}.cc\"]\n{rest}\n")
    }

    fn links<'a>(consumer: &'a Package, test: &str) -> Vec<&'a str> {
        let mut targets = consumer.targets.iter();
        let test = targets.find(|target| target.name.as_str() == test).unwrap();
        let mut links: Vec<_> = test.deps.iter().map(|dep| dep.reference.as_str()).collect();
        links.sort_unstable();
        links
    }

    /// Another version of the port that the same run stages could otherwise
    /// be what is tested.
    #[test]
    fn the_consumer_requires_the_very_version_and_links_what_each_language_can_use() {
        let c = "interface-c-standard = \"c11\"\n";
        let no_cxx = "interface-cxx-standard = \"none\"\n";
        let cxx = "interface-cxx-standard = \"c++17\"\n";
        let (_, generated) = consumer_of(
            &[
                library("both", &[c, cxx].concat()),
                library("c-only", &[c, no_cxx].concat()),
                library("cxx-only", cxx),
            ]
            .concat(),
        );
        let [dependency] = &generated.dependencies[..] else {
            panic!("{generated:?}");
        };
        assert_eq!(dependency.name.as_str(), "cabin-ports/answer");
        assert!(dependency.default_features);
        assert_eq!(
            dependency.source,
            cabin_core::DependencySource::Version("=1.2.3".parse().unwrap())
        );
        assert_eq!(
            links(&generated, "c"),
            ["cabin-ports/answer:both", "cabin-ports/answer:c-only"]
        );
        assert_eq!(
            links(&generated, "cxx"),
            ["cabin-ports/answer:both", "cabin-ports/answer:cxx-only"]
        );
    }

    /// The build refuses to link a target whose features are off.
    #[test]
    fn a_target_whose_features_are_not_on_by_default_is_not_tested() {
        let interface = "interface-c-standard = \"c11\"\ninterface-cxx-standard = \"c++17\"\n";
        let with = |feature: &str| format!("{interface}required-features = [\"{feature}\"]\n");
        let (mut consumer, generated) = consumer_of(
            &[
                library("always", interface),
                library("by-default", &with("on")),
                library("by-another", &with("deeper")),
                library("never", &with("off")),
            ]
            .concat(),
        );
        consumer.port_targets.sort_unstable();
        assert_eq!(
            consumer.port_targets,
            ["always", "by-another", "by-default"]
        );
        for test in ["c", "cxx"] {
            assert_eq!(
                links(&generated, test),
                [
                    "cabin-ports/answer:always",
                    "cabin-ports/answer:by-another",
                    "cabin-ports/answer:by-default"
                ]
            );
        }
    }

    /// One test links them all, so it compiles where every one of them
    /// can be used, whichever comes first.
    #[test]
    fn the_levels_of_a_test_suit_every_library_that_it_links() {
        let wide = r#"interface-c-standard = "c89"
interface-cxx-standard = { min = "c++11", max = "c++20" }"#;
        let narrow = r#"cxx-standard = "c++17"
interface-c-standard = "c99"
interface-cxx-standard = { min = "c++14", max = "c++17" }"#;
        let both = ["cabin-ports/answer:first", "cabin-ports/answer:second"];
        for [first, second] in [[wide, narrow], [narrow, wide]] {
            let (consumer, generated) =
                consumer_of(&[library("first", first), library("second", second)].concat());
            for test in ["c", "c-min", "cxx", "cxx-min"] {
                assert_eq!(links(&generated, test), both, "{test}");
            }
            let mut levels = compiled_at(&consumer);
            levels.sort_unstable();
            assert_eq!(
                levels,
                [
                    ("c", "c11"),
                    ("c-min", "c99"),
                    ("cxx", "c++17"),
                    ("cxx-min", "c++14")
                ]
            );
        }
        let up_to = |max: &str| {
            format!(
                r#"cxx-standard = "{max}"
interface-cxx-standard = {{ min = "c++11", max = "{max}" }}"#
            )
        };
        for [first, second] in [["c++17", "c++14"], ["c++14", "c++17"]] {
            let libraries = [
                library("first", &up_to(first)),
                library("second", &up_to(second)),
            ];
            let (consumer, generated) = consumer_of(&libraries.concat());
            for test in ["cxx", "cxx-min"] {
                assert_eq!(links(&generated, test), both, "{test}");
            }
            let mut levels = compiled_at(&consumer);
            levels.sort_unstable();
            assert_eq!(levels, [("cxx", "c++14"), ("cxx-min", "c++11")]);
        }
    }
}
