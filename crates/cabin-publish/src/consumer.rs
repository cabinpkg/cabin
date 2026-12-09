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
/// whether the port's `tests/<file>` exists.
///
/// A library is tested from C++ unless it declares no C++ interface,
/// and from C when it declares that or a C interface, as the ports
/// have always been tested.  Each language compiles at C11 / C++17,
/// moved into the range its libraries' interfaces admit.  That range is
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

    let mut manifest = format!(
        "[package]\nname = \"{GENERATED_CONSUMER}\"\nversion = \"0.0.0\"\n{}{}\n[dependencies]\n\"{name}\" = \"={}\"\n",
        standard_line(
            "c-standard",
            "main.c",
            "C",
            name,
            &c,
            CStandard::C11,
            &has_test
        )?,
        standard_line(
            "cxx-standard",
            "main.cc",
            "C++",
            name,
            &cxx,
            CxxStandard::Cxx17,
            &has_test
        )?,
        port.version
    );
    let mut tests = Vec::new();
    let c_links: Vec<&str> = c.iter().map(|(target, _)| *target).collect();
    let cxx_links: Vec<&str> = cxx.iter().map(|(target, _)| *target).collect();
    for (target, source, links) in [("c", "main.c", c_links), ("cxx", "main.cc", cxx_links)] {
        if links.is_empty() {
            continue;
        }
        let deps: Vec<String> = links
            .iter()
            .map(|library| format!("\"{name}:{library}\""))
            .collect();
        let _ = write!(
            manifest,
            "\n[target.{target}]\ntype = \"test\"\nsources = [\"{source}\"]\ndeps = [{}]\n",
            deps.join(", ")
        );
        tests.push((target, source));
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

/// The `<key> = "<level>"` line of the generated consumer for one
/// language, empty when no library of `port` has an interface in it.
/// `links` are those libraries with what each requires of a consumer;
/// the level is `default`, moved into what they all admit.  The
/// consumer test `tests/<file>` must exist exactly when `links` is not
/// empty.
fn standard_line<S: StandardLevel>(
    key: &str,
    file: &'static str,
    language: &'static str,
    port: &str,
    links: &[(&str, Requirement<S>)],
    default: S,
    has_test: impl Fn(&str) -> bool,
) -> Result<String, PublishError> {
    if links.is_empty() {
        if has_test(file) {
            return Err(PublishError::UnusedConsumerTest {
                port: port.to_owned(),
                file,
                language,
            });
        }
        return Ok(String::new());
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
    Ok(format!("{key} = \"{}\"\n", level.level_str()))
}

#[cfg(test)]
mod tests {
    use cabin_core::StandardDeclaration;
    use std::assert_matches;

    use super::*;

    fn plan(interfaces: &str, present: &[&str]) -> Result<GeneratedConsumer, PublishError> {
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
        generated_consumer(&port, |file| present.contains(&file))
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
