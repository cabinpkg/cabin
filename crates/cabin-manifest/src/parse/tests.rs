use camino::Utf8PathBuf;
use std::assert_matches;

use super::target::parse_target_kind;
use super::*;
use cabin_core::{
    DependencyKind, DependencySource, InstructionSet, TargetKind, TargetName, ValidationError,
};

fn parse_project(input: &str) -> Package {
    parse_manifest_str(input)
        .expect("manifest should parse")
        .package
        .expect("manifest should contain [package]")
}

fn parse_project_err(input: &str) -> ManifestError {
    parse_manifest_str(input).expect_err("manifest should fail to parse")
}

fn requirement<S>(min: S) -> cabin_core::InterfaceRequirement<S> {
    cabin_core::InterfaceRequirement::Requirement(cabin_core::StandardRequirement::at_least(min))
}

#[test]
fn a_network_path_in_a_manifest_is_refused_on_windows() {
    for table in [
        r#"[dependencies]
dep = { path = "//server/share/dep" }"#,
        r#"[workspace.dependencies]
dep = { path = "//server/share/dep" }"#,
        r#"[patch]
dep = { path = "//server/share/dep" }"#,
        r#"[toolchain]
cc = "//server/share/cc""#,
        r#"[build]
compiler-wrapper = "//server/share/wrapper""#,
        r#"[target.app]
type = "executable"
sources = ["//server/share/main.c"]"#,
        r#"[target.app]
type = "executable"
sources = ["main.c"]

[target.'cfg(os = "linux")'.sources]
app = ["//server/share/extra.c"]"#,
    ] {
        let manifest = format!("[package]\nname = \"hello\"\nversion = \"0.1.0\"\n\n{table}\n");
        let refused = match parse_manifest_str(&manifest) {
            Err(ManifestError::InvalidWorkspaceDependency(err)) => {
                matches!(*err, ManifestError::NetworkPath(_))
            }
            result => matches!(result, Err(ManifestError::NetworkPath(_))),
        };
        assert_eq!(refused, cfg!(windows), "{table}");
    }
}

const MINIMAL: &str = r#"
        [package]
        name = "hello"
        version = "0.1.0"
    "#;

const FULL: &str = r#"
        [package]
        name = "hello"
        version = "0.1.0"
        cxx-standard = "c++17"

        [target.hello]
        type = "executable"
        sources = ["src/main.cc"]
        include-dirs = ["include"]
        defines = ["HELLO=1"]
        deps = []
    "#;

#[test]
fn parses_minimal_manifest() {
    let package = parse_project(MINIMAL);
    assert_eq!(package.name.as_str(), "hello");
    assert_eq!(package.version.to_string(), "0.1.0");
    assert!(package.targets.is_empty());
    assert!(package.dependencies.is_empty());
}

#[test]
fn parses_executable_target() {
    let package = parse_project(FULL);
    assert_eq!(package.targets.len(), 1);
    let target = &package.targets[0];
    assert_eq!(target.name.as_str(), "hello");
    assert_eq!(target.kind, TargetKind::Executable);
    assert_eq!(target.sources, vec![Utf8PathBuf::from("src/main.cc")]);
    assert_eq!(target.include_dirs, vec![Utf8PathBuf::from("include")]);
    assert_eq!(target.defines, vec!["HELLO=1".to_string()]);
    assert!(target.deps.is_empty());
}

#[test]
fn import_std_is_an_opt_in_for_each_target() {
    let base = FULL.replace("c++17", "c++23");
    let old = parse_project(&base);
    let manifest = r#"
        [target.extra]
        type = "library"
        sources = ["lib.cc"]
        import-std = true
    "#;
    let package = parse_project(&format!("{base}{manifest}"));
    let find = |name: &str| {
        package
            .targets
            .iter()
            .find(|t| t.name.as_str() == name)
            .unwrap()
    };
    assert!(find("extra").language.import_std);
    assert!(!find("hello").language.import_std);
    assert_eq!(find("hello"), &old.targets[0]);
    let headers = r#"
        [target.headers]
        type = "header-only"
        import-std = true
    "#;
    let err = parse_project_err(&format!("{base}{headers}"));
    assert_matches!(err, ManifestError::HeaderOnlyImportsStd { target } if target == "headers");
}

#[test]
fn target_source_and_include_paths_with_spaces_round_trip_as_utf8() {
    // A path containing a space is valid UTF-8 and must survive
    // manifest parsing into a `Utf8PathBuf` byte-for-byte: camino
    // does not normalize or split on whitespace.
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"
            cxx-standard = "c++17"

            [target.hello]
            type = "executable"
            sources = ["src/my source.cc"]
            include-dirs = ["my include dir"]
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    assert_eq!(target.sources, vec![Utf8PathBuf::from("src/my source.cc")]);
    assert_eq!(
        target.include_dirs,
        vec![Utf8PathBuf::from("my include dir")]
    );
}

#[test]
fn target_unknown_fields_are_rejected() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.hello]
            type = "library"
            sources = ["src/lib.cc"]
            not-a-real-key = ["include"]
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::Toml(source) => {
            let message = source.to_string();
            assert!(
                message.contains("unknown field `not-a-real-key`"),
                "unexpected error: {message}"
            );
        }
        other => panic!("expected TOML parse error, got {other:?}"),
    }
}

#[test]
fn target_include_dirs_snake_case_is_rejected_as_unknown_field() {
    let manifest = r#"
[package]
name = "hello"
version = "0.1.0"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
include_dirs = ["include"]
"#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::Toml(source) => {
            let message = source.to_string();
            assert!(
                message.contains("unknown field"),
                "unexpected error: {message}"
            );
        }
        other => panic!("expected TOML parse error, got {other:?}"),
    }
}

#[test]
fn header_only_kind_is_accepted() {
    let manifest = r#"
            [package]
            name = "hdr"
            version = "0.1.0"

            [target.hdr]
            type = "header-only"
            include-dirs = ["include"]
            interface-cxx-standard = "c++17"
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    assert_eq!(target.kind, TargetKind::HeaderOnly);
    assert!(target.sources.is_empty());
}

/// A shared library is library-like: it carries a consumer interface
/// and may claim a native-library identity.
#[test]
fn shared_library_kind_is_accepted_with_an_interface() {
    let manifest = r#"
            [package]
            name = "greet"
            version = "0.1.0"
            c-standard = "c11"

            [target.greet]
            type = "shared-library"
            sources = ["src/greet.c"]
            include-dirs = ["include"]
            defines = ["GREET_BUILD"]
            interface-defines = ["GREET_SHARED"]
            links = "greet"
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    assert_eq!(target.kind, TargetKind::SharedLibrary);
    assert_eq!(target.interface_defines, ["GREET_SHARED"]);
    assert_eq!(target.links.as_deref(), Some("greet"));
}

#[test]
fn header_only_snake_case_kind_is_rejected() {
    let manifest = r#"
            [package]
            name = "hdr"
            version = "0.1.0"

            [target.hdr]
            type = "header_only"
            include-dirs = ["include"]
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::UnknownTargetType { target, value } => {
            assert_eq!(target, "hdr");
            assert_eq!(value, "header_only");
        }
        other => panic!("expected UnknownTargetType, got {other:?}"),
    }
}

#[test]
fn header_only_rejects_sources() {
    let manifest = r#"
            [package]
            name = "hdr"
            version = "0.1.0"

            [target.hdr]
            type = "header-only"
            sources = ["src/empty.cc"]
            include-dirs = ["include"]
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::HeaderOnlyDeclaresSources { target } => {
            assert_eq!(target, "hdr");
        }
        other => panic!("expected HeaderOnlyDeclaresSources, got {other:?}"),
    }
}

#[test]
fn package_and_target_language_standards_parse() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            c-standard = "c11"
            cxx-standard = "c++17"
            interface-cxx-standard = "c++14"

            [target.core]
            type = "library"
            sources = ["src/core.cc"]
            cxx-standard = "c++20"
            interface-cxx-standard = "c++17"
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.c_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CStandard::C11
        ))
    );
    assert_eq!(
        package.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CxxStandard::Cxx17
        ))
    );
    assert_eq!(
        package.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(requirement(
            cabin_core::CxxStandard::Cxx14
        )))
    );
    assert_eq!(package.language.interface_c_standard, None);
    let core = &package.targets[0];
    assert_eq!(
        core.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CxxStandard::Cxx20
        ))
    );
    assert_eq!(
        core.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(requirement(
            cabin_core::CxxStandard::Cxx17
        )))
    );
    assert_eq!(core.language.c_standard, None);
}

#[test]
fn gnu_dialect_spellings_are_rejected_as_unknown_values() {
    for (field, value) in [
        ("c-standard", "gnu11"),
        ("cxx-standard", "gnu++20"),
        ("interface-cxx-standard", "gnu++17"),
    ] {
        let manifest = format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"
                {field} = "{value}"
            "#
        );
        let err = parse_project_err(&manifest);
        let message = err.to_string();
        assert!(
            message.contains(&format!("standard `{value}`")),
            "unexpected error for {field}: {message}"
        );
        // Plain unknown-value diagnostics: no gnu-extensions hint.
        assert!(
            !message.contains("gnu-extensions"),
            "unexpected error for {field}: {message}"
        );
    }
}

#[test]
fn standard_aliases_normalize_immediately() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            c-standard = "c90"
            cxx-standard = "c++03"
            interface-cxx-standard = "c++03"
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.c_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CStandard::C89
        ))
    );
    assert_eq!(
        package.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CxxStandard::Cxx98
        ))
    );
    assert_eq!(
        package.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(requirement(
            cabin_core::CxxStandard::Cxx98
        )))
    );
}

#[test]
fn gnu_extensions_parses_at_package_and_target_level() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            gnu-extensions = true

            [target.core]
            type = "library"
            sources = ["src/core.cc"]
            gnu-extensions = false

            [target.portable]
            type = "library"
            sources = ["src/portable.cc"]
            gnu-extensions = "if-available"
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.gnu_extensions,
        Some(cabin_core::GnuExtensions::On)
    );
    assert_eq!(
        package.targets[0].language.gnu_extensions,
        Some(cabin_core::GnuExtensions::Off)
    );
    assert_eq!(
        package.targets[1].language.gnu_extensions,
        Some(cabin_core::GnuExtensions::IfAvailable)
    );

    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            gnu-extensions = "if-available"

            [target.core]
            type = "library"
            sources = ["src/core.cc"]

            [target.strict]
            type = "library"
            sources = ["src/strict.cc"]
            gnu-extensions = false
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.gnu_extensions,
        Some(cabin_core::GnuExtensions::IfAvailable)
    );
    let effective = |index: usize| {
        cabin_core::effective_gnu_extensions(&package.language, &package.targets[index])
    };
    assert_eq!(effective(0), cabin_core::GnuExtensions::IfAvailable);
    assert_eq!(effective(1), cabin_core::GnuExtensions::Off);

    // Any other value is rejected by the manifest schema, naming the
    // accepted ones.
    for value in [r#""true""#, r#""yes""#, "1"] {
        let err = parse_project_err(&format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"
                gnu-extensions = {value}
            "#
        ));
        assert_matches!(err, ManifestError::Toml(_), "got {err:?}");
        assert!(
            err.to_string()
                .contains(r#"`true`, `false`, or `"if-available"`"#),
            "unexpected error for {value}: {err}"
        );
    }
}

#[test]
fn none_is_accepted_only_on_interface_fields() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-c-standard = "none"

            [target.core]
            type = "library"
            sources = ["src/core.cc"]
            interface-cxx-standard = "none"
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.interface_c_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::None
        ))
    );
    assert_eq!(
        package.targets[0].language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::None
        ))
    );

    for field in ["c-standard", "cxx-standard"] {
        let manifest = format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"
                {field} = "none"
            "#
        );
        let err = parse_project_err(&manifest);
        assert!(
            err.to_string().contains("`none` is only valid on"),
            "unexpected error for {field}: {err}"
        );
    }
}

#[test]
fn range_like_standard_strings_point_at_the_table_syntax() {
    for (field, value) in [
        ("c-standard", ">=c11"),
        ("cxx-standard", "c++17,c++20"),
        ("interface-c-standard", "<=c17"),
        ("interface-cxx-standard", ">=c++17"),
        ("interface-cxx-standard", "c++17..c++20"),
    ] {
        let manifest = format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"
                {field} = "{value}"
            "#
        );
        let err = parse_project_err(&manifest);
        assert!(
            err.to_string().contains(r#"{ min = "...", max = "..." }"#),
            "unexpected error for {field}: {err}"
        );
    }
}

#[test]
fn interface_range_tables_parse_and_validate() {
    // A bounded C++ interface requirement parses into typed bounds;
    // the C twin keeps parity.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            c-standard = "c11"
            interface-cxx-standard = { min = "c++14", max = "c++20" }
            interface-c-standard = { min = "c99", max = "c17" }
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::Requirement(
                cabin_core::StandardRequirement::bounded(
                    cabin_core::CxxStandard::Cxx14,
                    Some(cabin_core::CxxStandard::Cxx20)
                )
                .unwrap()
            )
        ))
    );
    assert_eq!(
        package.language.interface_c_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::Requirement(
                cabin_core::StandardRequirement::bounded(
                    cabin_core::CStandard::C99,
                    Some(cabin_core::CStandard::C17)
                )
                .unwrap()
            )
        ))
    );

    // A min-only table is the same as the string form.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-cxx-standard = { min = "c++14" }
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.language.interface_cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::InterfaceRequirement::Requirement(
                cabin_core::StandardRequirement::at_least(cabin_core::CxxStandard::Cxx14)
            )
        ))
    );
}

#[test]
fn interface_range_tables_reject_invalid_shapes() {
    // Empty range: min newer than max.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-cxx-standard = { min = "c++20", max = "c++14" }
        "#;
    let err = parse_project_err(manifest);
    assert!(
        err.to_string().contains("empty C++ interface requirement"),
        "unexpected error: {err}"
    );

    // Missing min.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-cxx-standard = { max = "c++20" }
        "#;
    let err = parse_project_err(manifest);
    assert!(
        err.to_string().contains("missing `min`"),
        "unexpected error: {err}"
    );

    // Range tables are interface-only.
    for (field, range, advice) in [
        ("c-standard", r#"{ min = "c11" }"#, "interface-c-standard"),
        (
            "cxx-standard",
            r#"{ min = "c++17", max = "c++20" }"#,
            "only valid on `interface-c-standard` / `interface-cxx-standard`",
        ),
    ] {
        let err = parse_project_err(&format!("{MINIMAL}\n{field} = {range}"));
        assert!(err.to_string().contains(advice), "unexpected error: {err}");
        assert_matches!(
            err,
            ManifestError::RangeOnImplementationStandard { field: named } if named == field
        );
    }

    // The marker and the bounds cannot be combined.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-cxx-standard = { workspace = true, min = "c++14" }
        "#;
    let err = parse_project_err(manifest);
    assert!(
        err.to_string()
            .contains("cannot be combined with `min` / `max`"),
        "unexpected error: {err}"
    );
}

#[test]
fn workspace_interface_defaults_accept_range_tables() {
    let manifest = r#"
            [workspace]
            members = []
            interface-cxx-standard = { min = "c++14", max = "c++20" }
        "#;
    let parsed = parse_manifest_str(manifest).expect("manifest should parse");
    let workspace = parsed.workspace.expect("workspace");
    assert_eq!(
        workspace.standards.interface_cxx_standard,
        Some(cabin_core::InterfaceRequirement::Requirement(
            cabin_core::StandardRequirement::bounded(
                cabin_core::CxxStandard::Cxx14,
                Some(cabin_core::CxxStandard::Cxx20)
            )
            .unwrap()
        ))
    );

    let manifest = "
            [workspace]
            members = []
            interface-cxx-standard = { workspace = true }
        ";
    let err = parse_project_err(manifest);
    assert!(
        err.to_string()
            .contains("not valid on the `[workspace]` table"),
        "unexpected error: {err}"
    );
}

/// The root's table is where the shared interface standards are defined.
#[test]
fn workspace_interface_defaults_are_values_and_no_markers() {
    use cabin_core::{CStandard, CxxStandard, InterfaceRequirement};
    let standards = |c: &str, cxx: &str| {
        parse_manifest_str(&format!(
            "[workspace]\nmembers = []\ninterface-c-standard = {c}\ninterface-cxx-standard = {cxx}\n"
        ))
        .map(|parsed| {
            let standards = parsed.workspace.unwrap().standards;
            (
                standards.interface_c_standard.unwrap(),
                standards.interface_cxx_standard.unwrap(),
            )
        })
    };
    assert_eq!(
        standards(r#""none""#, r#""c++17""#).unwrap(),
        (InterfaceRequirement::None, requirement(CxxStandard::Cxx17))
    );
    assert_eq!(
        standards(r#"{ min = "c99", max = "c17" }"#, r#""none""#).unwrap(),
        (
            InterfaceRequirement::Requirement(
                cabin_core::StandardRequirement::bounded(CStandard::C99, Some(CStandard::C17))
                    .unwrap()
            ),
            InterfaceRequirement::None
        )
    );
    assert_eq!(
        standards(r#""c11""#, r#"{ min = "c++14" }"#).unwrap(),
        (requirement(CStandard::C11), requirement(CxxStandard::Cxx14))
    );
    let none = r#""none""#;
    let marker = "{ workspace = true }";
    for (c, cxx, wrong) in [
        (marker, none, "interface-c-standard"),
        (none, marker, "interface-cxx-standard"),
    ] {
        assert_matches!(
            standards(c, cxx),
            Err(ManifestError::WorkspaceMarkerOnWorkspaceTable { field }) if field == wrong
        );
    }
    let marker = "{ workspace = false }";
    assert!(standards(marker, none).is_err());
    assert!(standards(none, marker).is_err());
}

#[test]
fn invalid_standard_value_lists_valid_spellings() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++2x"
        "#;
    let err = parse_project_err(manifest);
    let message = err.to_string();
    assert!(message.contains("c++2x"), "unexpected error: {message}");
    assert!(
        message.contains("c++98, c++11, c++14, c++17, c++20, c++23, c++26"),
        "unexpected error: {message}"
    );
}

#[test]
fn c_standard_value_in_cxx_slot_is_rejected() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c11"
        "#;
    let err = parse_project_err(manifest);
    assert!(
        err.to_string().contains("unknown C++ standard `c11`"),
        "unexpected error: {err}"
    );
}

#[test]
fn interface_standard_on_executable_like_targets_is_rejected() {
    for (kind, field, value) in [
        ("executable", "interface-cxx-standard", "c++17"),
        ("test", "interface-c-standard", "c11"),
        ("example", "interface-cxx-standard", "c++20"),
    ] {
        let manifest = format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"

                [target.app]
                type = "{kind}"
                sources = ["src/main.cc"]
                {field} = "{value}"
            "#
        );
        let err = parse_project_err(&manifest);
        let message = err.to_string();
        assert!(
            message.contains(field) && message.contains(kind),
            "expected rejection naming `{field}` on `{kind}`, got: {message}"
        );
    }
}

/// The field is the only mistake.
#[test]
fn only_a_library_has_an_interface_standard() {
    let manifest = |kind: &str, field: &str| {
        format!(
            r#"{MINIMAL}
        cxx-standard = "c++17"

        [target.app]
        type = "{kind}"
        sources = ["app.cc"]
        {field}
"#
        )
    };
    let other_kinds = ["executable", "test", "example", "plugin"];
    for kind in other_kinds {
        parse_project(&manifest(kind, ""));
    }
    for (name, value) in [
        ("interface-c-standard", "c11"),
        ("interface-cxx-standard", "c++17"),
    ] {
        let field = format!("{name} = \"{value}\"");
        parse_project(&manifest("library", &field));
        for kind in other_kinds {
            assert_matches!(
                parse_project_err(&manifest(kind, &field)),
                ManifestError::InterfaceFieldOnNonLibrary { target, kind: named, field }
                    if target == "app" && named == kind && field == name
            );
        }
    }
}

/// Nothing links a plugin, so it passes nothing on.
#[test]
fn a_plugin_has_no_public_dependency() {
    let manifest = |public: bool| {
        format!(
            r#"{MINIMAL}
        c-standard = "c11"

        [target.lib]
        type = "library"
        sources = ["lib.c"]

        [target.filter]
        type = "plugin"
        sources = ["filter.c"]
        deps = [{{ name = "lib", public = {public} }}]
"#
        )
    };
    parse_project(&manifest(false));
    assert_matches!(
        parse_project_err(&manifest(true)),
        ManifestError::InterfaceFieldOnNonLibrary { target, kind, field: "public" }
            if target == "filter" && kind == "plugin"
    );
}

#[test]
fn interface_defines_parse_on_libraries_only() {
    let target = |kind: &str, body: &str| {
        format!(
            r#"
                [package]
                name = "foo"
                version = "0.1.0"

                [target.lib]
                type = "{kind}"
                {body}
            "#
        )
    };
    let package = parse_project(&target(
        "header-only",
        r#"interface-cxx-standard = "c++17"
                interface-defines = ["FOO_HEADER_ONLY", "FOO_LEVEL=2 3"]"#,
    ));
    assert_eq!(
        package.targets[0].interface_defines,
        ["FOO_HEADER_ONLY", "FOO_LEVEL=2 3"]
    );

    let package = parse_project(&target(
        "library",
        r#"sources = ["a.c"]
                c-standard = "c11"
                interface-defines = ["FOO_API=1"]"#,
    ));
    assert_eq!(package.targets[0].interface_defines, ["FOO_API=1"]);

    for value in [
        "",
        "=1",
        "1FOO",
        "-DFOO",
        "FOO BAR",
        "FOO=a\\nb",
        "FOO=\\u202Eb",
        "FOO=1\", \"FOO=2",
    ] {
        let err = parse_project_err(&target(
            "library",
            &format!(
                r#"sources = ["a.c"]
                interface-defines = ["{value}"]"#
            ),
        ));
        assert_matches!(
            &err,
            ManifestError::InvalidInterfaceDefine { target, .. } if target == "lib",
            "{value:?}: {err:?}"
        );
    }

    let err = parse_project_err(&target(
        "header-only",
        r#"interface-cxx-standard = "c++17"
                defines = ["FOO"]"#,
    ));
    assert_matches!(&err, ManifestError::HeaderOnlyDeclaresDefines { target } if target == "lib");

    let err = parse_project_err(&target(
        "plugin",
        r#"sources = ["main.c"]
                deps = [{ name = "other", public = true }]"#,
    ));
    assert_matches!(
        &err,
        ManifestError::InterfaceFieldOnNonLibrary { field, .. } if *field == "public"
    );

    for kind in ["executable", "plugin"] {
        let err = parse_project_err(&target(
            kind,
            r#"sources = ["main.c"]
                interface-defines = ["FOO"]"#,
        ));
        assert_matches!(
            &err,
            ManifestError::InterfaceFieldOnNonLibrary { field, .. } if *field == "interface-defines"
        );
    }
}

#[test]
fn implementation_standard_on_executable_is_accepted() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"

            [target.app]
            type = "executable"
            sources = ["src/main.cc"]
            cxx-standard = "c++20"
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Declared(
            cabin_core::CxxStandard::Cxx20
        ))
    );
}

#[test]
fn compiled_language_without_standard_is_rejected() {
    // No built-in defaults: a compiled language must have an
    // effective standard from the target or `[package]` tier.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"

            [target.app]
            type = "executable"
            sources = ["src/main.cc"]
        "#;
    let err = parse_project_err(manifest);
    match &err {
        ManifestError::MissingLanguageStandard {
            target,
            language,
            field,
        } => {
            assert_eq!(target, "app");
            assert_eq!(*language, "C++");
            assert_eq!(*field, "cxx-standard");
        }
        other => panic!("expected MissingLanguageStandard, got {other:?}"),
    }
    let message = err.to_string();
    assert!(
        message.contains("cxx-standard") && message.contains("workspace = true"),
        "message must name the field and the workspace opt-in: {message}"
    );

    // A declared C++ standard does not cover C sources.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = "c++17"

            [target.app]
            type = "executable"
            sources = ["src/main.cc", "src/util.c"]
        "#;
    let err = parse_project_err(manifest);
    match &err {
        ManifestError::MissingLanguageStandard {
            language, field, ..
        } => {
            assert_eq!(*language, "C");
            assert_eq!(*field, "c-standard");
        }
        other => panic!("expected MissingLanguageStandard, got {other:?}"),
    }
}

/// Whichever platform the manifest is read on.
#[test]
fn sources_of_one_platform_need_a_standard_too() {
    for (standard, own, elsewhere, missing) in [
        ("c-standard = \"c11\"", "main.c", "extra.cc", "cxx-standard"),
        (
            "cxx-standard = \"c++17\"",
            "main.cc",
            "extra.c",
            "c-standard",
        ),
    ] {
        for os in ["linux", "windows"] {
            let err = parse_project_err(&format!(
                r#"{MINIMAL}
        {standard}

        [target.app]
        type = "executable"
        sources = ["{own}"]

        [target.'cfg(os = "{os}")'.sources]
        app = ["{elsewhere}"]
"#
            ));
            assert_matches!(
                err,
                ManifestError::MissingLanguageStandard { target, field, .. }
                    if target == "app" && field == missing,
                "{os}"
            );
        }
    }
}

#[test]
fn target_level_standard_covers_its_compiled_language() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"

            [target.app]
            type = "executable"
            sources = ["src/main.c"]
            c-standard = "c17"
        "#;
    parse_project(manifest);
}

#[test]
fn workspace_marker_counts_as_declared_standard() {
    // The marker resolves (or errors) at workspace load; for
    // coverage purposes opting in is declaring.
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"
            cxx-standard = { workspace = true }

            [target.app]
            type = "executable"
            sources = ["src/main.cc"]
        "#;
    parse_project(manifest);
}

#[test]
fn header_only_without_interface_standard_is_rejected() {
    let manifest = r#"
            [package]
            name = "hdr"
            version = "0.1.0"

            [target.hdr]
            type = "header-only"
            include-dirs = ["include"]
        "#;
    let err = parse_project_err(manifest);
    match &err {
        ManifestError::HeaderOnlyMissingInterfaceStandard { target } => {
            assert_eq!(target, "hdr");
        }
        other => panic!("expected HeaderOnlyMissingInterfaceStandard, got {other:?}"),
    }
    let message = err.to_string();
    assert!(
        message.contains("interface-c-standard") && message.contains("interface-cxx-standard"),
        "message must name both interface fields: {message}"
    );

    // An implementation standard alone does not describe the
    // headers' requirement.
    let manifest = r#"
            [package]
            name = "hdr"
            version = "0.1.0"
            cxx-standard = "c++17"

            [target.hdr]
            type = "header-only"
            include-dirs = ["include"]
        "#;
    let err = parse_project_err(manifest);
    assert_matches!(
        err,
        ManifestError::HeaderOnlyMissingInterfaceStandard { .. }
    );
}

#[test]
fn header_only_interface_standard_at_either_level_is_accepted() {
    for fields in [
        ("", "interface-c-standard = \"c11\""),
        ("interface-cxx-standard = \"c++17\"", ""),
        ("interface-c-standard = { workspace = true }", ""),
    ] {
        let (package_field, target_field) = fields;
        let manifest = format!(
            r#"
                [package]
                name = "hdr"
                version = "0.1.0"
                {package_field}

                [target.hdr]
                type = "header-only"
                include-dirs = ["include"]
                {target_field}
            "#
        );
        parse_project(&manifest);
    }
}

#[test]
fn misspelled_standard_field_hits_generic_unknown_field_path() {
    let manifest = r#"
            [package]
            name = "foo"
            version = "0.1.0"

            [target.app]
            type = "executable"
            sources = ["src/main.cc"]
            cxx-std = "c++20"
        "#;
    let err = parse_project_err(manifest);
    assert!(
        err.to_string().contains("unknown field"),
        "unexpected error: {err}"
    );
}

#[test]
fn executable_accepts_mixed_c_and_cpp_sources() {
    // Target kinds describe artifact role only; the parser
    // accepts both C/C++ source extensions under any
    // executable / library / test / example target.  Source-
    // language classification is per-file in the planner.
    let manifest = r#"
            [package]
            name = "exe"
            version = "0.1.0"
            c-standard = "c11"
            cxx-standard = "c++17"

            [target.exe]
            type = "executable"
            sources = ["src/main.c", "src/helper.cc"]
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    assert_eq!(target.kind, TargetKind::Executable);
    assert_eq!(
        target.sources,
        vec![
            Utf8PathBuf::from("src/main.c"),
            Utf8PathBuf::from("src/helper.cc"),
        ]
    );
}

#[test]
fn omitted_optional_arrays_default_to_empty() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.hello]
            type = "executable"
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    assert!(target.sources.is_empty());
    assert!(target.include_dirs.is_empty());
    assert!(target.defines.is_empty());
    assert!(target.deps.is_empty());
}

#[test]
fn parses_all_supported_target_kinds() {
    let manifest = r#"
            [package]
            name = "many"
            version = "0.1.0"
            cxx-standard = "c++17"
            interface-cxx-standard = "c++17"

            [target.a]
            type = "library"

            [target.b]
            type = "executable"

            [target.c]
            type = "test"
            sources = ["tests/e.cc"]

            [target.d]
            type = "example"
            sources = ["examples/f.cc"]

            [target.e]
            type = "header-only"
            include-dirs = ["include"]
        "#;
    let package = parse_project(manifest);
    let kinds: Vec<TargetKind> = package.targets.iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        vec![
            TargetKind::Library,
            TargetKind::Executable,
            TargetKind::Test,
            TargetKind::Example,
            TargetKind::HeaderOnly,
        ]
    );
}

#[test]
fn manifest_size_is_limited() {
    let mut manifest = MINIMAL.to_owned();
    manifest.push_str(&"\n".repeat(crate::MAX_MANIFEST_BYTES - manifest.len()));
    assert!(parse_manifest_str(&manifest).is_ok());
    manifest.push('\n');
    assert_matches!(
        parse_manifest_str(&manifest),
        Err(ManifestError::TooLarge { .. })
    );
}

/// The place of an error in the text that is shown for it, what stands
/// there, and its label.
fn marked(err: &ManifestError) -> (usize, String, String) {
    use miette::Diagnostic as _;
    let label = err.labels().unwrap().next().unwrap();
    let source = err.source_code().unwrap();
    let marked = source.read_span(label.inner(), 0, 0).unwrap();
    (
        label.offset(),
        String::from_utf8(marked.data().to_vec()).unwrap(),
        label.label().unwrap().to_owned(),
    )
}

/// The parser quotes the manifest, whose URLs may hold credentials.
#[test]
fn a_parse_error_marks_its_place_and_shows_no_credentials() {
    let url = "https://mallory:sécret@example.com/app";
    let text = format!("# {url}{MINIMAL}\nunknown-key = \"MIT\"\n");
    let is_unknown = |reason: &str| {
        for expected in ["unknown", "unknown-key"] {
            assert!(names(reason).any(|word| word == expected), "{reason}");
        }
    };
    let ManifestError::Toml(source) = parse_project_err(&text) else {
        panic!("an unknown field is an error of the parser");
    };
    // In memory the error says it all.
    let shown = source.to_string();
    assert!(shown.contains("unknown-key = \"MIT\""), "{shown}");
    is_unknown(&shown);

    let err = |text: &str, source| {
        let path = "app/cabin.toml".into();
        ManifestError::TomlAt(Box::new(crate::error::ManifestParseError::from_toml(
            path, text, source,
        )))
    };
    let located = err(&text, source);
    let renamed = located.located_at("cabin.toml of app 1.0.0".to_owned());
    let (_, place, reason) = marked(&renamed);
    assert!(place.starts_with("unknown-key"), "{place}");
    is_unknown(&reason);
    // The place is shown beside it.
    assert!(!reason.contains("MIT"), "{reason}");
    let shown = renamed.to_string();
    assert!(shown.contains("cabin.toml of app 1.0.0"), "{shown}");
    assert!(!shown.contains("app/cabin.toml"), "{shown}");
    let ManifestError::TomlAt(renamed) = renamed else {
        panic!("the kind of error stays");
    };
    assert_eq!(renamed.source_text.name(), "cabin.toml of app 1.0.0");
    let excerpt = renamed.source_text.inner();
    assert!(excerpt.contains("example.com/app"), "{excerpt}");
    assert!(!excerpt.contains("cret"), "{excerpt}");
    assert!(!excerpt.contains("mallory"), "{excerpt}");

    // The line of the mistake itself, and the end of the file.
    let text = format!("[package]\nrepository = \"{url}\n");
    let ManifestError::Toml(source) = parse_project_err(&text) else {
        panic!("an open string is an error of the parser");
    };
    let shown = source.to_string();
    assert!(!shown.contains("cret"), "{shown}");
    assert!(!shown.contains("mallory"), "{shown}");
    let ManifestError::Toml(source) = parse_project_err("[package]\nname =") else {
        panic!("a missing value is an error of the parser");
    };
    let located = err("[package]\nname =", source);
    let place = marked(&located);
    assert_eq!(marked(&located.located_at("elsewhere".to_owned())), place);

    // The name of a key may hold them too.
    let text = format!("[package]\n\"{url}\" = 1\n");
    let ManifestError::Toml(source) = parse_project_err(&text) else {
        panic!("an unknown field is an error of the parser");
    };
    let (_, _, reason) = marked(&err(&text, source));
    assert!(reason.contains("example.com/app"), "{reason}");
    assert!(!reason.contains("cret"), "{reason}");
    assert!(!reason.contains("mallory"), "{reason}");
}

#[test]
fn repeated_condition_text_is_limited() {
    use std::fmt::Write as _;
    // A condition of about 64 KiB: 16 entries fit in 1 MiB, 17 do not.
    let condition = format!(r#"os = "{}""#, "a".repeat(65_000));
    let manifest = |entries: usize| {
        let mut manifest = format!("{MINIMAL}\n[target.'cfg({condition})'.dependencies]\n");
        for index in 0..entries {
            writeln!(manifest, "dep{index} = \"1\"").unwrap();
        }
        manifest
    };
    assert!(parse_manifest_str(&manifest(16)).is_ok());
    assert_matches!(
        parse_manifest_str(&manifest(17)),
        Err(ManifestError::RepeatedConditionsTooLarge { .. })
    );

    // Each kind of entry counts, and so does each table.
    let other = condition.replace('a', "b");
    for (condition, entry) in [
        (&condition, "dev-dependencies.dep = \"1\""),
        (&condition, "build-dependencies.dep = \"1\""),
        (&condition, "toolchain.cc = \"gcc\""),
        (&condition, "profile.cflags = [\"-g\"]"),
        (&condition, "profile.dev.cflags = [\"-g\"]"),
        (&condition, "sources.lib = [\"lib.c\"]"),
        (&condition, "interface-defines.lib = [\"LIB\"]"),
        (&other, "dependencies.other = \"1\""),
    ] {
        let manifest = |entries: usize| {
            format!(
                r#"{}
[target.'cfg({condition})']
{entry}

[target.lib]
type = "library"
c-standard = "c11"
"#,
                manifest(entries)
            )
        };
        assert!(parse_manifest_str(&manifest(15)).is_ok(), "{entry}");
        assert_matches!(
            parse_manifest_str(&manifest(16)),
            Err(ManifestError::RepeatedConditionsTooLarge { .. }),
            "{entry}"
        );
    }
}

#[test]
fn empty_manifest_errors() {
    let err = parse_manifest_str("").unwrap_err();
    assert_matches!(err, ManifestError::EmptyManifest);
}

#[test]
fn missing_project_name_errors() {
    let manifest = r#"
            [package]
            version = "0.1.0"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(err, ManifestError::Toml(_));
}

#[test]
fn invalid_semver_errors() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "not-a-version"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::Version { value, .. } => assert_eq!(value, "not-a-version"),
        other => panic!("expected ManifestError::Version, got {other:?}"),
    }
}

/// The words of a message, each name in one piece.
fn names(message: &str) -> impl Iterator<Item = &str> {
    message.split(|c: char| !matches!(c, '-' | '_') && !c.is_ascii_alphanumeric())
}

#[test]
fn unknown_target_type_errors() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.hello]
            type = "wasm_executable"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    let message = err.to_string();
    for kind in [
        "library",
        "shared-library",
        "plugin",
        "header-only",
        "executable",
        "test",
        "example",
    ] {
        assert!(
            names(&message).any(|name| name == kind),
            "{kind}: {message}"
        );
    }
    match err {
        ManifestError::UnknownTargetType { target, value } => {
            assert_eq!(target, "hello");
            assert_eq!(value, "wasm_executable");
        }
        other => panic!("expected UnknownTargetType, got {other:?}"),
    }
}

#[test]
fn unknown_target_dep_now_passes_through_to_planner() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.hello]
            type = "executable"
            deps = ["external"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].deps[0],
        cabin_core::TargetDep::private("external")
    );
}

#[test]
fn empty_package_name_errors() {
    let manifest = r#"
            [package]
            name = ""
            version = "0.1.0"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Validation(ValidationError::EmptyPackageName)
    );
}

#[test]
fn whitespace_package_name_errors() {
    let manifest = r#"
            [package]
            name = "hello world"
            version = "0.1.0"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Validation(ValidationError::PackageNameContainsWhitespace(_))
    );
}

/// The manifest is an identity boundary: `[package].name` and every
/// dependency key go through the lowercase package grammar, with no
/// folding.
#[test]
fn mixed_case_package_and_dependency_names_error() {
    for manifest in [
        r#"[package]
name = "Boa"
version = "0.1.0"
"#,
        r#"[package]
name = "boa"
version = "0.1.0"
[dependencies]
"scope/Boa" = "1"
"#,
        r#"[package]
name = "boa"
version = "0.1.0"
[dev-dependencies]
"scope/b.oa" = "1"
"#,
    ] {
        let err = parse_manifest_str(manifest).unwrap_err();
        assert_matches!(
            err,
            ManifestError::Validation(ValidationError::InvalidPackageName(_)),
            "{manifest}: {err:?}"
        );
    }
}

#[test]
fn empty_target_name_errors() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.""]
            type = "executable"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Validation(ValidationError::EmptyTargetName)
    );
}

#[test]
fn whitespace_target_name_errors() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target."has space"]
            type = "executable"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Validation(ValidationError::TargetNameContainsWhitespace(_))
    );
}

/// A quoted target name with path metacharacters must be rejected
/// at manifest-parse time.  The build planner joins
/// `target.name.as_str()` into object, library, and executable
/// paths, so accepting `[target."/tmp/out"]` would let a
/// malicious package write artifacts outside `--build-dir`.
#[test]
fn path_unsafe_target_name_errors() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target."/tmp/out"]
            type = "executable"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Validation(ValidationError::UnsafeTargetName(_)),
        "expected UnsafeTargetName, got {err:?}"
    );
}

/// Cross-package dep references use the `package:target` form.  The
/// `:` is outside the path-safe target-name grammar, so deps are
/// stored as raw strings (not `TargetName`) and validated only at
/// resolution time.
#[test]
fn qualified_cross_package_dep_round_trips_as_raw_string() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = ["other-pkg:lib"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].deps,
        vec![cabin_core::TargetDep::private("other-pkg:lib")]
    );
}

/// The `{ name = ... }` table form without `public` means the same
/// private edge as the string shorthand.
#[test]
fn target_dep_table_form_defaults_private() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = [{ name = "fmt" }]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].deps,
        vec![cabin_core::TargetDep::private("fmt")]
    );
}

#[test]
fn target_dep_table_form_accepts_explicit_public() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = ["local", { name = "fmt", public = true }, { name = "ssl", public = false }]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].deps,
        vec![
            cabin_core::TargetDep::private("local"),
            cabin_core::TargetDep {
                reference: "fmt".to_owned(),
                public: true,
            },
            cabin_core::TargetDep::private("ssl"),
        ]
    );
}

/// The table form keeps the reference exactly as written: a bare
/// name that will later resolve to a dependency package's
/// library-like target stays pre-alias here, because alias
/// resolution happens in the planner against a concrete package
/// graph - visibility is attached to the *resolved* edge there.
#[test]
fn target_dep_public_works_on_alias_and_qualified_references() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = [{ name = "fmt", public = true }, { name = "foo:opt", public = true }]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.targets[0].deps,
        vec![
            cabin_core::TargetDep {
                reference: "fmt".to_owned(),
                public: true,
            },
            cabin_core::TargetDep {
                reference: "foo:opt".to_owned(),
                public: true,
            },
        ]
    );
}

#[test]
fn target_dep_table_form_rejects_unknown_fields() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = [{ name = "fmt", export = true }]
        "#;
    let err = parse_project_err(manifest);
    let rendered = err.to_string();
    assert!(
        rendered.contains("export"),
        "error should name the unknown field, got: {rendered}"
    );
}

#[test]
fn target_dep_table_form_requires_name() {
    let manifest = r#"
            [package]
            name = "hello"
            version = "0.1.0"

            [target.exe]
            type = "executable"
            deps = [{ public = true }]
        "#;
    let err = parse_project_err(manifest);
    let rendered = err.to_string();
    assert!(
        rendered.contains("name"),
        "error should name the missing field, got: {rendered}"
    );
}

#[test]
fn parse_target_kind_rejects_unknown() {
    let err = parse_target_kind("t", "exe").unwrap_err();
    match err {
        ManifestError::UnknownTargetType { target, value } => {
            assert_eq!(target, "t");
            assert_eq!(value, "exe");
        }
        other => panic!("expected UnknownTargetType, got {other:?}"),
    }
}

// -------------------------------------------------------------------
// [dependencies] / [workspace] (path deps, workspace tables)
// -------------------------------------------------------------------

#[test]
fn parses_path_dependency() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            greet = { path = "../greet" }
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.dependencies.len(), 1);
    let dep = &package.dependencies[0];
    assert_eq!(dep.name.as_str(), "greet");
    assert_eq!(
        dep.source,
        DependencySource::Path(Utf8PathBuf::from("../greet"))
    );
}

#[test]
fn parses_workspace_with_members() {
    let manifest = r#"
            [workspace]
            members = ["packages/*", "tools/hello"]
        "#;
    let parsed = parse_manifest_str(manifest).unwrap();
    assert!(parsed.package.is_none());
    let ws = parsed.workspace.expect("[workspace] should be present");
    assert_eq!(ws.members, vec!["packages/*", "tools/hello"]);
}

#[test]
fn pure_workspace_preserves_root_policy_settings() {
    let manifest = r#"
            [workspace]
            members = ["packages/*"]

            [profile.release]
            opt-level = 0

            [toolchain]
            cxx = "clang++"

            [build]
            compiler-wrapper = "ccache"

            [patch]
            fmt = { path = "../fmt" }
        "#;
    let parsed = parse_manifest_str(manifest).unwrap();
    assert!(parsed.package.is_none());

    let release = cabin_core::ProfileName::new("release").unwrap();
    assert_eq!(
        parsed
            .root_settings
            .profiles
            .get(&release)
            .and_then(|p| p.opt_level),
        Some(cabin_core::OptLevel::O0)
    );
    assert_eq!(
        parsed
            .root_settings
            .toolchain
            .general
            .get(cabin_core::ToolKind::CxxCompiler)
            .map(cabin_core::ToolSpec::display)
            .as_deref(),
        Some("clang++")
    );
    assert_eq!(
        parsed.root_settings.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Name("ccache".into()),
        })
    );
    assert_eq!(parsed.root_settings.patches.entries.len(), 1);
}

#[test]
fn pure_workspace_rejects_package_level_tables() {
    for (table, expected) in [
        ("[profile]\ncflags = [\"-Wall\"]", "[profile]"),
        (
            "[target.'cfg(os = \"linux\")'.profile]\ncflags = [\"-Wall\"]",
            "[target.'cfg(os = \"linux\")'.profile]",
        ),
        (
            "[target.'cfg(os = \"linux\")'.profile.dev]\ncxxflags = [\"-Wall\"]",
            "[target.'cfg(os = \"linux\")'.profile]",
        ),
        (
            "[target.'cfg(os = \"linux\")'.dependencies]\nfmt = \"^10\"",
            "[target.'cfg(os = \"linux\")'.dependencies]",
        ),
        (
            "[target.'cfg(os = \"linux\")'.interface-defines]\nlib = [\"FOO\"]",
            "[target.'cfg(os = \"linux\")'.interface-defines]",
        ),
        ("[dependencies]\nfmt = \"^10\"", "[dependencies]"),
        ("[dev-dependencies]\nfmt = \"^10\"", "[dev-dependencies]"),
        (
            "[build-dependencies]\nfmt = \"^10\"",
            "[build-dependencies]",
        ),
        ("[features]\nextra = []", "[features]"),
    ] {
        let manifest = format!(
            r#"[workspace]
members = ["packages/*"]

{table}
"#
        );
        let err = parse_manifest_str(&manifest).unwrap_err();
        let actual = match &err {
            ManifestError::ProfileFlagsWithoutPackage { table }
            | ManifestError::PackageTableWithoutPackage { table } => table.as_str(),
            other => panic!("{table}: unexpected error {other:?}"),
        };
        assert_eq!(actual, expected, "{table}");
        assert_eq!(
            matches!(err, ManifestError::ProfileFlagsWithoutPackage { .. }),
            expected.contains("profile"),
            "{table}"
        );
    }
}

#[test]
fn a_workspace_without_a_package_has_no_conditional_package_table() {
    for (table, entry) in [
        ("dev-dependencies", r#"fmt = "^10""#),
        ("build-dependencies", r#"fmt = "^10""#),
        ("sources", r#"lib = ["a.c"]"#),
    ] {
        let err = parse_manifest_str(&format!(
            r#"[workspace]
members = ["packages/*"]

[target.'cfg(os = "linux")'.{table}]
{entry}
"#
        ))
        .unwrap_err();
        let ManifestError::PackageTableWithoutPackage { table: named } = &err else {
            panic!("{table}: {err:?}");
        };
        assert_eq!(table_key(named), ["target", r#"cfg(os = "linux")"#, table]);
    }
}

#[test]
fn a_named_target_has_no_dependency_table() {
    for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let err = parse_project_err(&format!(
            r#"{MINIMAL}
        [target.app]
        type = "executable"

        [target.app.{table}]
        fmt = "^10"
"#
        ));
        let ManifestError::TargetSpecificDependenciesNotSupported { section } = &err else {
            panic!("{table}: {err:?}");
        };
        assert_eq!(table_key(section), ["target", "app", table]);
    }
}

/// The keys of a dotted key, in whichever quotes, or none for a text that is no
/// key.
fn dotted_key(text: &str) -> Vec<String> {
    let keys = toml_edit::Key::parse(text).unwrap_or_default();
    keys.iter().map(|key| key.get().to_owned()).collect()
}

/// The same for a table header.
fn table_key(header: &str) -> Vec<String> {
    let key = header
        .strip_prefix('[')
        .and_then(|key| key.strip_suffix(']'));
    dotted_key(key.unwrap_or_default())
}

#[test]
fn a_target_without_a_package_is_named_by_its_table() {
    for name in ["app", "app.cli"] {
        let err = parse_manifest_str(&format!(
            r#"[workspace]
members = ["packages/*"]

[target.'{name}']
type = "executable"
sources = ["main.c"]
c-standard = "c17"
"#
        ))
        .unwrap_err();
        let ManifestError::PackageTableWithoutPackage { table } = &err else {
            panic!("{name}: {err:?}");
        };
        assert_eq!(table_key(table), ["target", name]);
        let message = err.to_string();
        assert!(message.contains(table), "{message}");
        // That would be one of an array of tables.
        assert!(!message.contains(&format!("[{table}")), "{message}");
    }
}

#[test]
fn parses_workspace_with_root_project() {
    let manifest = r#"
            [package]
            name = "root"
            version = "0.1.0"

            [workspace]
            members = ["packages/*"]
        "#;
    let parsed = parse_manifest_str(manifest).unwrap();
    assert!(parsed.package.is_some());
    assert!(parsed.workspace.is_some());
}

#[test]
fn a_dependency_cannot_say_workspace_false() {
    for source in [
        "",
        r#"version = "1", "#,
        r#"path = "../lib", "#,
        r#"version = "1", path = "../lib", "#,
    ] {
        let err = parse_manifest_str(&format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = {{ {source}workspace = false }}\n"
        ))
        .unwrap_err();
        assert_matches!(
            err,
            ManifestError::WorkspaceDependencyExplicitlyDisabled { .. },
            "{source}"
        );
    }
}

#[test]
fn a_workspace_dependency_cannot_also_name_a_path_or_version() {
    let parse = |source: &str| {
        parse_manifest_str(&format!(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
lib = {{ workspace = true, {source} }}
"#
        ))
        .unwrap_err()
    };
    for source in [r#"path = "../lib""#, r#"version = "1""#] {
        assert_matches!(
            parse(source),
            ManifestError::WorkspaceDependencyHasOtherSource { name } if name == "lib",
            "{source}"
        );
    }
    assert_matches!(
        parse(r#"path = "../lib", version = "1""#),
        ManifestError::DependencyHasPathAndVersion { name } if name == "lib"
    );
}

#[test]
fn an_invalid_shared_package_field_names_its_table() {
    for (field, message) in [
        (
            "version = \"one\"",
            "invalid version \"one\" in [workspace.package]",
        ),
        (
            "license = \"Nope\"",
            "invalid `[workspace.package] license`",
        ),
        (
            "repository = \"http://example.org/code\"",
            "invalid `[workspace.package] repository`",
        ),
        (
            "description = \"\"",
            "invalid `[workspace.package] description`",
        ),
        (
            "keywords = [\"two words\"]",
            "invalid `[workspace.package] keywords`",
        ),
        // Each names a file of one package.
        ("readme = \"README.md\"", "failed to parse cabin.toml"),
        ("license-file = \"LICENSE\"", "failed to parse cabin.toml"),
    ] {
        let err = parse_manifest_str(&format!("[workspace.package]\n{field}\n")).unwrap_err();
        assert!(err.to_string().starts_with(message), "{err}");
    }
}

#[test]
fn workspace_dependencies_name_a_requirement_or_a_path() {
    let workspace = |entry: &str| {
        parse_manifest_str(&format!(
            "[workspace]\nmembers = []\n\n[workspace.dependencies]\n{entry}\n"
        ))
        .map(|parsed| {
            let mut entries = parsed.workspace.unwrap().dependencies.into_iter();
            let entry = entries.next().unwrap();
            assert_eq!(entries.next(), None);
            entry
        })
        .map_err(|err| match err {
            ManifestError::InvalidWorkspaceDependency(source) => *source,
            other => panic!("{other:?}"),
        })
    };
    for entry in [r#"lib = "1.2""#, r#"lib = { version = "1.2" }"#] {
        let (name, dep) = workspace(entry).unwrap();
        assert_eq!(name.as_str(), "lib");
        assert_eq!(
            dep.source,
            DependencySource::Version(semver::VersionReq::parse("^1.2").unwrap())
        );
        assert_eq!(dep.requirement.as_deref(), Some("1.2"));
    }
    let (_, dep) = workspace(r#"lib = { path = "components/lib" }"#).unwrap();
    assert_eq!(dep.source, DependencySource::Path("components/lib".into()));
    assert_eq!(dep.requirement, None);

    assert_matches!(
        workspace(r#"lib = { path = "lib", version = "1" }"#).unwrap_err(),
        ManifestError::DependencyHasPathAndVersion { .. }
    );
    assert_matches!(
        workspace("lib = {}").unwrap_err(),
        ManifestError::DependencyMissingSource { .. }
    );
    assert_matches!(
        workspace(r#"lib = { version = "1", features = [""] }"#).unwrap_err(),
        ManifestError::EmptyDependencyFeatureName { .. }
    );
    // Reported whether or not a member uses the entry.
    assert_matches!(
        workspace(r#"lib = "one""#).unwrap_err(),
        ManifestError::InvalidDependencyRequirement { .. }
    );
}

#[test]
fn package_field_markers_take_only_workspace_true() {
    let package = |fields: &str| {
        parse_manifest_str(&format!("[package]\nname = \"app\"\n{fields}\n"))
            .map(|parsed| parsed.package.unwrap())
    };
    let both = package("version.workspace = true\nlicense = { workspace = true }").unwrap();
    assert!(both.inherited.version && both.inherited.license);
    assert_eq!(both.workspace_marker_field(), Some("version"));
    for bad in [
        "version = { workspace = false }",
        "version = { workspace = true, value = \"1.0.0\" }",
        "version = {}",
    ] {
        assert_matches!(package(bad).unwrap_err(), ManifestError::Toml(_), "{bad}");
    }
    for (bad, expected) in [
        ("version = 1", "expected a string or `{ workspace = true }`"),
        (
            "keywords = 1",
            "expected an array of strings or `{ workspace = true }`",
        ),
    ] {
        let err = package(bad).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    }
}

#[test]
fn invalid_workspace_members_errors() {
    let manifest = r#"
            [workspace]
            members = "not-an-array"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(err, ManifestError::Toml(_));
}

// -------------------------------------------------------------------
// versioned dependencies
// -------------------------------------------------------------------

#[test]
fn parses_string_version_dependency() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = ">=10.0.0 <11.0.0"
        "#;
    let package = parse_project(manifest);
    let dep = &package.dependencies[0];
    assert_eq!(dep.name.as_str(), "fmt");
    match &dep.source {
        DependencySource::Version(req) => {
            assert!(req.matches(&semver::Version::parse("10.2.1").unwrap()));
            assert!(!req.matches(&semver::Version::parse("11.0.0").unwrap()));
        }
        other => panic!("expected Version source, got {other:?}"),
    }
}

/// A scoped `[package]` name and scoped (quoted) dependency keys
/// parse to their full verbatim identity; TOML requires the quotes
/// because `/` is not a bare-key character.  Both requirement
/// spellings (string and rich table) work unchanged.
#[test]
fn parses_scoped_package_and_dependency_names() {
    let manifest = r#"
            [package]
            name = "fmtlib/fmt"
            version = "0.1.0"

            [dependencies]
            "gabime/spdlog" = ">=1.14 <2"
            "google/gtest" = { version = "^1.14" }
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.name.as_str(), "fmtlib/fmt");
    let names: Vec<&str> = package
        .dependencies
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    assert!(names.contains(&"gabime/spdlog"));
    assert!(names.contains(&"google/gtest"));
}

#[test]
fn parses_table_version_dependency() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = { version = "^1.13.0" }
        "#;
    let package = parse_project(manifest);
    match &package.dependencies[0].source {
        DependencySource::Version(req) => {
            assert!(req.matches(&semver::Version::parse("1.13.5").unwrap()));
            assert!(!req.matches(&semver::Version::parse("2.0.0").unwrap()));
        }
        other => panic!("expected Version source, got {other:?}"),
    }
}

#[test]
fn a_requirement_alone_sets_nothing_else() {
    let bare = parse_project(&format!("{MINIMAL}\n[dependencies]\nfmt = \">=10, <11\""));
    assert_eq!(
        bare.dependencies,
        [cabin_core::Dependency {
            name: PackageName::new("fmt").unwrap(),
            source: DependencySource::Version(semver::VersionReq::parse(">=10, <11").unwrap()),
            kind: DependencyKind::Normal,
            optional: false,
            features: Vec::new(),
            default_features: true,
            condition: None,
            ignore_interface_standard: false,
            targets: std::collections::BTreeSet::new(),
        }]
    );
    for same in [
        r#"fmt = { version = ">=10, <11" }"#,
        r#"fmt = "\u003E=10, \u003C11""#,
    ] {
        let package = parse_project(&format!("{MINIMAL}\n[dependencies]\n{same}"));
        assert_eq!(package.dependencies, bare.dependencies, "{same}");
    }
}

/// A package declares a name once per kind, whatever the conditions.
#[test]
fn a_condition_does_not_allow_a_second_declaration() {
    let manifest = |condition: &str, table: &str| {
        format!(
            r#"{MINIMAL}
        [{condition}dependencies]
        fmt = "1"

        [target.'cfg(os = "windows")'.{table}]
        fmt = "2"
"#
        )
    };
    for first in ["", "target.'cfg(os = \"linux\")'."] {
        assert_matches!(
            parse_project_err(&manifest(first, "dependencies")),
            ManifestError::Validation(ValidationError::DuplicateDependency {
                name,
                kind: DependencyKind::Normal,
            }) if name == "fmt",
            "{first}"
        );
        let package = parse_project(&manifest(first, "dev-dependencies"));
        assert_eq!(package.dependencies.len(), 2, "{first}");
    }
}

#[test]
fn a_dependency_names_no_empty_feature() {
    for table in ["dependencies", "target.'cfg(os = \"linux\")'.dependencies"] {
        let err = parse_project_err(&format!(
            "{MINIMAL}\n[{table}]\nfmt = {{ version = \"1\", features = [\"a\", \"\"] }}"
        ));
        assert_matches!(
            err,
            ManifestError::EmptyDependencyFeatureName { name } if name == "fmt",
            "{table}"
        );
    }
}

#[test]
fn a_value_of_the_wrong_type_is_told_what_can_stand_there() {
    for (line, forms) in [
        ("[dependencies]\nfmt = 10", &["string", "table"][..]),
        (
            "interface-cxx-standard = 20",
            &["string", "workspace", "min"],
        ),
    ] {
        let err = parse_project_err(&format!("{MINIMAL}\n{line}"));
        assert_matches!(err, ManifestError::Toml(_), "{line}");
        for form in forms {
            assert!(
                names(&err.to_string()).any(|name| name == *form),
                "{form}: {err}"
            );
        }
    }
}

#[test]
fn parses_mixed_path_and_version_dependencies() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            greet = { path = "../greet" }
            fmt = ">=10"
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.dependencies.len(), 2);
    // BTreeMap iteration is sorted; 'fmt' < 'greet'.
    let fmt = &package.dependencies[0];
    let greet = &package.dependencies[1];
    assert_eq!(fmt.name.as_str(), "fmt");
    assert_matches!(fmt.source, DependencySource::Version(_));
    assert_eq!(greet.name.as_str(), "greet");
    assert_matches!(greet.source, DependencySource::Path(_));
}

#[test]
fn dependency_with_both_path_and_version_errors() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            greet = { path = "../greet", version = "1.0" }
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::DependencyHasPathAndVersion { name } => assert_eq!(name, "greet"),
        other => panic!("expected DependencyHasPathAndVersion, got {other:?}"),
    }
}

#[test]
fn dependency_with_neither_path_nor_version_errors() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            greet = { }
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::DependencyMissingSource { name } => assert_eq!(name, "greet"),
        other => panic!("expected DependencyMissingSource, got {other:?}"),
    }
}

#[test]
fn invalid_string_version_requirement_errors() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = ">>>"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::InvalidDependencyRequirement {
            name, requirement, ..
        } => {
            assert_eq!(name, "fmt");
            assert_eq!(requirement, ">>>");
        }
        other => panic!("expected InvalidDependencyRequirement, got {other:?}"),
    }
}

#[test]
fn dependency_table_with_truly_unknown_field_errors_at_toml_layer() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = { version = "1.0", "made-up-key" = true }
        "#;
    // Fields that aren't in the typed `RawDependencyTable` shape
    // are still rejected at the TOML layer via `deny_unknown_fields`,
    // by name.
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(err, ManifestError::Toml(_));
    assert!(
        err.to_string().contains("unknown field `made-up-key`"),
        "{err}"
    );
}

#[test]
fn parses_supported_version_requirement_shapes() {
    // Smoke-test the requirement subset called out in the spec.
    let cases: &[(&str, &str)] = &[
        ("=1.2.3", "1.2.3"),
        (">=1.2.3", "1.2.3"),
        (">1.2.3", "1.2.4"),
        ("<=1.2.3", "1.2.3"),
        ("<2.0.0", "1.9.9"),
        (">=1.2.3 <2.0.0", "1.5.0"),
        ("^1.2.3", "1.5.0"),
        ("^0.2.3", "0.2.4"),
        ("^0.0.3", "0.0.3"),
        ("*", "9.9.9"),
    ];
    for (req_str, version_str) in cases {
        let manifest = format!(
            r#"
                [package]
                name = "app"
                version = "0.1.0"

                [dependencies]
                pkg = "{req_str}"
                "#,
        );
        let package = parse_project(&manifest);
        match &package.dependencies[0].source {
            DependencySource::Version(req) => {
                let v = semver::Version::parse(version_str).unwrap();
                assert!(
                    req.matches(&v),
                    "requirement {req_str:?} should match {version_str}"
                );
            }
            other => panic!("expected Version source for {req_str:?}, got {other:?}"),
        }
    }
}

// -----------------------------------------------------------------
// features
// -----------------------------------------------------------------

#[test]
fn features_parse_with_default_and_implications() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            default = ["simd"]
            simd = []
            ssl = []
            full = ["simd", "ssl"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.features.default, vec!["simd".to_string()]);
    assert_eq!(package.features.features.len(), 3);
    assert_eq!(
        package.features.features["full"],
        vec!["simd".to_string(), "ssl".into()]
    );
}

#[test]
fn features_reject_reserved_default_as_normal_feature() {
    // `default` and `"default"` are the same TOML key, so the TOML
    // layer rejects the duplicate before Cabin's semantic
    // validation runs.
    let conflict = r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            default = []
            "default" = []
        "#;
    let err = parse_manifest_str(conflict);
    assert!(err.is_err());
}

#[test]
fn features_unknown_reference_errors() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            full = ["ssl"]
        "#;
    match parse_manifest_str(manifest).unwrap_err() {
        ManifestError::Validation(ValidationError::UnknownFeatureReference {
            referrer,
            referenced,
        }) => {
            assert_eq!(referrer, "full");
            assert_eq!(referenced, "ssl");
        }
        other => panic!("expected UnknownFeatureReference, got {other:?}"),
    }
}

#[test]
fn features_invalid_name_errors() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            "foo/bar" = []
        "#;
    let refused = parse_manifest_str(manifest).unwrap_err();
    assert!(
        matches!(
            &refused,
            ManifestError::Validation(ValidationError::InvalidFeatureName(name)) if name == "foo/bar"
        ),
        "{refused:?}"
    );
}

#[test]
fn target_required_features_parse_into_model() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            cxx-standard = "c++17"

            [features]
            ssl = []

            [target.tls]
            type = "library"
            sources = ["src/tls.cc"]
            required-features = ["ssl"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.targets[0].required_features, vec!["ssl"]);
}

#[test]
fn target_links_parses_into_model() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.zlib]
            type = "library"
            sources = ["src/z.c"]
            links = "z"
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.targets[0].links.as_deref(), Some("z"));
}

/// `links` values that pass the identity grammar include the `+` and
/// `.` forms real native libraries use; a target without the key has
/// no claim.
#[test]
fn target_links_accepts_identity_grammar_and_defaults_to_none() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            cxx-standard = "c++17"

            [target.wrap]
            type = "library"
            sources = ["src/wrap.cc"]
            links = "stdc++.v6"

            [target.plain]
            type = "library"
            sources = ["src/plain.cc"]
        "#;
    let package = parse_project(manifest);
    let links: Vec<_> = package
        .targets
        .iter()
        .map(|t| (t.name.as_str(), t.links.as_deref()))
        .collect();
    // `Package::targets` is name-sorted, never declaration-ordered.
    assert_eq!(links, vec![("plain", None), ("wrap", Some("stdc++.v6"))]);
}

#[test]
fn target_links_rejects_invalid_values() {
    for bad in ["", "lib z", "z/1", "z:1", "z\u{e9}"] {
        // TOML literal strings take the value verbatim, so no escape
        // dialect mismatch can leak into the case under test.
        let manifest = format!(
            r#"
                [package]
                name = "demo"
                version = "0.1.0"
                c-standard = "c11"

                [target.zlib]
                type = "library"
                sources = ["src/z.c"]
                links = '{bad}'
            "#
        );
        match parse_manifest_str(&manifest).unwrap_err() {
            ManifestError::Validation(ValidationError::InvalidLinksValue(value)) => {
                assert_eq!(value, bad);
            }
            other => panic!("expected InvalidLinksValue for {bad:?}, got {other:?}"),
        }
    }
}

#[test]
fn target_links_rejected_on_non_library_kinds() {
    for kind in ["executable", "test", "example", "header-only"] {
        // Header-only targets must declare an interface standard, so
        // give that case one; the links gate must still fire.
        let sources = if kind == "header-only" {
            "interface-c-standard = \"c11\"".to_owned()
        } else {
            "sources = [\"src/main.c\"]".to_owned()
        };
        let manifest = format!(
            r#"
                [package]
                name = "demo"
                version = "0.1.0"
                c-standard = "c11"

                [target.app]
                type = "{kind}"
                {sources}
                links = "z"
            "#
        );
        match parse_manifest_str(&manifest).unwrap_err() {
            ManifestError::Validation(ValidationError::LinksOnNonLibraryTarget {
                target,
                kind: got,
                links,
            }) => {
                assert_eq!(target, "app");
                assert_eq!(got, kind);
                assert_eq!(links, "z");
            }
            other => panic!("expected LinksOnNonLibraryTarget for {kind}, got {other:?}"),
        }
    }
}

#[test]
fn target_include_dirs_cannot_escape_the_package_root() {
    // The dirs a dependency declares land on its *consumers'* compile
    // lines, so an escape here aims the include search at a directory
    // the publishing package never shipped.
    let parents = [
        "../sibling",
        "nested/../../up",
        "./../up",
        // Rejected even though the components net out inside the
        // package: `nested` may be a symlink, which makes the `..`
        // land wherever its target's parent is.
        "nested/../up",
    ];
    for bad in parents {
        match refuse_include_dir(bad) {
            ValidationError::TargetIncludeDirHasParent { target, path } => {
                assert_eq!((target.as_str(), path.as_str()), ("lib", bad));
            }
            other => panic!("expected a `..` refusal for {bad:?}, got {other:?}"),
        }
    }
    // A leading `/` is a root component under the Windows path parser
    // too, so this case is the one absolute shape both platforms
    // agree on.  A drive-prefixed or UNC entry is a single ordinary
    // component off Windows and is deliberately not asserted here.
    match refuse_include_dir("/etc/ssl") {
        ValidationError::TargetIncludeDirIsAbsolute { target, path } => {
            assert_eq!((target.as_str(), path.as_str()), ("lib", "/etc/ssl"));
        }
        other => panic!("expected an absolute-path refusal, got {other:?}"),
    }
}

/// The refusal a `library` target declaring `dir` alongside a plain
/// relative dir produces at manifest load.
fn refuse_include_dir(dir: &str) -> ValidationError {
    let manifest = format!(
        r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.lib]
            type = "library"
            sources = ["src/lib.c"]
            include-dirs = ["include", {dir:?}]
        "#
    );
    match parse_manifest_str(&manifest).unwrap_err() {
        ManifestError::Validation(err) => err,
        other => panic!("expected a validation refusal for {dir:?}, got {other:?}"),
    }
}

#[test]
fn defines_and_header_paths_take_no_control_character() {
    const TARGET: &str = r#"[target.app]
type = "executable"
sources = ["a.c"]"#;
    let define = (
        r#"defines = ["OK=1", "A=b\u000Bc"]"#,
        r#"`defines` entry "A=b\u{b}c""#,
    );
    let include_dir = (
        r#"include-dirs = ["ok", "a\u009Bb"]"#,
        r#"`include-dirs` entry "a\u{9b}b""#,
    );
    let c_pch = (r#"c-pch = "a\u000C.h""#, r#"`c-pch` entry "a\u{c}.h""#);
    let cxx_pch = (r#"cxx-pch = "a\u007F.h""#, r#"`cxx-pch` entry "a\u{7f}.h""#);
    for (table, entries) in [
        (TARGET, &[define, include_dir, c_pch, cxx_pch][..]),
        ("[profile]", &[define, include_dir]),
        ("[profile.dev]", &[define, include_dir]),
        (
            r#"[target.'cfg(os = "linux")'.profile]"#,
            &[define, include_dir],
        ),
        (
            r#"[target.'cfg(os = "linux")'.profile.dev]"#,
            &[define, include_dir],
        ),
    ] {
        for (entry, shown) in entries {
            let manifest = format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

{table}
{entry}
"#
            );
            let message = parse_manifest_str(&manifest).unwrap_err().to_string();
            assert!(
                message.contains(&format!("{shown} contains a control character")),
                "{manifest}: {message}"
            );
        }
    }
}

#[test]
fn target_include_dirs_keep_package_relative_paths() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.lib]
            type = "library"
            sources = ["src/lib.c"]
            include-dirs = ["include", "./vendor/include", "a/b"]
        "#;
    let parsed = parse_manifest_str(manifest).unwrap();
    let dirs = &parsed.package.unwrap().targets[0].include_dirs;
    assert_eq!(dirs, &["include", "./vendor/include", "a/b"]);
}

#[test]
fn duplicate_links_across_targets_is_rejected() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.one]
            type = "library"
            sources = ["src/one.c"]
            links = "z"

            [target.two]
            type = "library"
            sources = ["src/two.c"]
            links = "z"
        "#;
    match parse_manifest_str(manifest).unwrap_err() {
        ManifestError::Validation(ValidationError::DuplicateTargetLinks {
            links,
            first,
            second,
        }) => {
            assert_eq!(links, "z");
            assert_eq!(first, "one");
            assert_eq!(second, "two");
        }
        other => panic!("expected DuplicateTargetLinks, got {other:?}"),
    }
}

/// Distinct identities across targets of one package are fine - the
/// per-package rule is uniqueness of the claimed value, not a cap of
/// one claim per package.
#[test]
fn distinct_links_across_targets_are_accepted() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.one]
            type = "library"
            sources = ["src/one.c"]
            links = "z"

            [target.two]
            type = "library"
            sources = ["src/two.c"]
            links = "png"
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.targets.len(), 2);
}

/// A `links` key inside a `[target.'cfg(...)']` table falls through
/// the generic conditional-table rejection - cfg tables are not
/// buildable targets and gain no feature-specific arm.
#[test]
fn links_under_cfg_target_table_is_rejected_generically() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.'cfg(family = "unix")']
            links = "z"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::InvalidConditionalTargetTable { .. },
        "expected the generic conditional-table rejection, got {err:?}"
    );
}

#[test]
fn target_required_features_reject_undeclared_feature() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"
            cxx-standard = "c++17"

            [target.tls]
            type = "library"
            sources = ["src/tls.cc"]
            required-features = ["ssl"]
        "#;
    match parse_manifest_str(manifest).unwrap_err() {
        ManifestError::Validation(ValidationError::UnknownRequiredFeature { target, feature }) => {
            assert_eq!(target, "tls");
            assert_eq!(feature, "ssl");
        }
        other => panic!("expected UnknownRequiredFeature, got {other:?}"),
    }
}

#[test]
fn features_cycle_errors() {
    let manifest = r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            a = ["b"]
            b = ["a"]
        "#;
    match parse_manifest_str(manifest).unwrap_err() {
        ManifestError::Validation(ValidationError::FeatureCycle(_)) => {}
        other => panic!("expected FeatureCycle, got {other:?}"),
    }
}

// -----------------------------------------------------------------
// Dependency kinds: parsing the package-dep tables, rejecting
// unsupported syntax, and round-tripping kind information into
// `Package::dependencies`.
// -----------------------------------------------------------------

fn deps_of_kind(package: &Package, kind: DependencyKind) -> Vec<&cabin_core::Dependency> {
    package
        .dependencies
        .iter()
        .filter(|d| d.kind == kind)
        .collect()
}

#[test]
fn parses_each_package_dep_kind_section() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = ">=10"

            [dev-dependencies]
            gtest = "^1.14"
        "#,
    );
    for (kind, expected_name) in [
        (DependencyKind::Normal, "fmt"),
        (DependencyKind::Dev, "gtest"),
    ] {
        let deps = deps_of_kind(&package, kind);
        assert_eq!(deps.len(), 1, "{kind:?} should have one dep");
        assert_eq!(deps[0].name.as_str(), expected_name);
        assert_eq!(deps[0].kind, kind);
    }
}

#[test]
fn unknown_top_level_table_is_rejected_by_deny_unknown_fields() {
    // Generic coverage that any unrecognized top-level table is
    // rejected by serde's `deny_unknown_fields`.  Use a token
    // that does not correspond to any past or planned feature
    // so future grammar changes are not pinned to a specific
    // name.
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [not-a-real-table]
            anything = 1
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        err,
        ManifestError::Toml(_) | ManifestError::TomlAt(_),
        "expected unknown-table TOML error, got {err:?}"
    );
}

/// An entry that still carries `system` asked for a library of the
/// system.  Read past, it would name a registry package instead, so
/// it is refused in every dependency table, whatever it is set to.
#[test]
fn the_removed_system_key_is_refused_in_every_dependency_table() {
    for table in [
        "[dependencies]",
        "[dev-dependencies]",
        "[build-dependencies]",
        r#"[target.'cfg(os = "linux")'.dependencies]"#,
    ] {
        for value in ["true", "false"] {
            let manifest = format!(
                r#"[package]
name = "app"
version = "0.1.0"

{table}
zlib = {{ version = ">=1.2", system = {value} }}
"#
            );
            let err = parse_manifest_str(&manifest).unwrap_err();
            assert_matches!(
                &err,
                ManifestError::SystemDependencyRemoved { name, table: at }
                    if name == "zlib" && at == table,
                "{table} {value}: {err:?}"
            );
        }
    }
}

#[test]
fn same_package_name_across_different_kinds_is_allowed() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = ">=10"

            [dev-dependencies]
            fmt = ">=10"
        "#,
    );
    // The duplicate-policy spec: same name across kinds is allowed.
    assert_eq!(deps_of_kind(&package, DependencyKind::Normal).len(), 1);
    assert_eq!(deps_of_kind(&package, DependencyKind::Dev).len(), 1);
}

#[test]
fn dev_dependency_path_dependency_is_accepted_in_metadata() {
    // Dev deps with `path = "..."` are declaration-only for
    // ordinary commands; we accept them at parse time and surface
    // them through `package.dependencies` so `cabin metadata`
    // lists them (`cabin test` activates them as graph edges).
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dev-dependencies]
            harness = { path = "../harness" }
        "#,
    );
    let deps = deps_of_kind(&package, DependencyKind::Dev);
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0].name.as_str(), "harness");
    assert_eq!(deps[0].kind, DependencyKind::Dev);
    assert_matches!(deps[0].source, DependencySource::Path(_));
}

#[test]
fn optional_dependency_is_parsed_with_optional_flag() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = { version = ">=10", optional = true }
        "#;
    let package = parse_project(manifest);
    let dep = package
        .dependencies
        .iter()
        .find(|d| d.name.as_str() == "fmt")
        .unwrap();
    assert!(dep.optional);
    assert_eq!(dep.kind, DependencyKind::Normal);
    assert!(dep.features.is_empty());
    assert!(dep.default_features);
}

#[test]
fn build_dependency_targets_parse_and_are_rejected_elsewhere() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build-dependencies]
            gen = { path = "../gen", targets = ["gen", "codegen", "gen"] }
        "#,
    );
    let build = deps_of_kind(&package, DependencyKind::Build);
    let names: Vec<&str> = build[0].targets.iter().map(TargetName::as_str).collect();
    assert_eq!(names, ["codegen", "gen"]);

    for section in ["dependencies", "dev-dependencies"] {
        let err = parse_project_err(&format!(
            r#"[package]
name = "app"
version = "0.1.0"

[{section}]
gen = {{ path = "../gen", targets = ["gen"] }}
"#
        ));
        assert_matches!(
            err,
            ManifestError::TargetsNotSupportedForKind { .. },
            "{section}: {err:?}"
        );
    }
    let err = parse_project_err(
        r#"[package]
name = "app"
version = "0.1.0"

[build-dependencies]
gen = { path = "../gen", targets = [] }
"#,
    );
    assert_matches!(err, ManifestError::EmptyDependencyTargets { .. });
}

#[test]
fn optional_on_dev_dependency_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dev-dependencies]
            gtest = { version = "^1", optional = true }
        "#;
    match parse_manifest_str(manifest).unwrap_err() {
        ManifestError::OptionalNotSupportedForKind { name, kind } => {
            assert_eq!(name, "gtest");
            assert_eq!(kind, DependencyKind::Dev);
        }
        other => panic!("expected OptionalNotSupportedForKind, got {other:?}"),
    }
}

#[test]
fn build_dependencies_parse_as_the_build_kind() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build-dependencies]
            gen = { path = "../gen", features = ["fast"] }

            [target.'cfg(os = "linux")'.build-dependencies]
            protoc = { version = "^25", optional = true }
        "#,
    );
    let build = deps_of_kind(&package, DependencyKind::Build);
    assert_eq!(build.len(), 2);
    assert_eq!(build[0].name.as_str(), "gen");
    assert_eq!(build[0].features, ["fast"]);
    assert!(!build[0].optional);
    assert_eq!(build[1].name.as_str(), "protoc");
    assert!(build[1].optional);
    assert_eq!(
        build[1].condition.as_ref().map(ToString::to_string),
        Some("os = \"linux\"".to_owned()),
    );
}

#[test]
fn ignore_interface_standard_is_parsed_per_edge() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = { version = ">=10", ignore-interface-standard = true }
            zlib = { version = ">=1.2" }

            [dev-dependencies]
            gtest = { version = "^1", ignore-interface-standard = true }
        "#;
    let package = parse_project(manifest);
    let flag_of = |name: &str| {
        package
            .dependencies
            .iter()
            .find(|d| d.name.as_str() == name)
            .unwrap()
            .ignore_interface_standard
    };
    assert!(flag_of("fmt"));
    assert!(!flag_of("zlib"), "the opt-out is per-edge, never implied");
    assert!(flag_of("gtest"), "dev edges accept the opt-out too");
}

#[test]
fn ignore_interface_standard_string_form_stays_unset() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = ">=10"
        "#;
    let package = parse_project(manifest);
    assert!(!package.dependencies[0].ignore_interface_standard);
}

#[test]
fn ignore_interface_standard_is_parsed_on_conditional_dependencies() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.dependencies]
            fmt = { version = ">=10", ignore-interface-standard = true }
        "#;
    let package = parse_project(manifest);
    let dep = package
        .dependencies
        .iter()
        .find(|d| d.name.as_str() == "fmt")
        .unwrap();
    assert!(dep.ignore_interface_standard);
    assert!(dep.condition.is_some(), "the condition must be preserved");
}

#[test]
fn unsupported_dependency_section_yields_toml_error() {
    // `[test-dependencies]` is not a recognized top-level
    // section.  `RawManifest` declares `deny_unknown_fields`
    // so a typo cannot silently drop dependencies - the
    // TOML layer surfaces an `unknown field` error pointing
    // at the offending section name.
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [test-dependencies]
            gtest = "^1"
        "#;
    let err = parse_project_err(manifest);
    let rendered = format!("{err}");
    assert!(
        rendered.contains("test-dependencies"),
        "error should name the offending section: {rendered}"
    );
}

#[test]
fn target_cfg_dependency_round_trips_condition() {
    // `[target.'cfg(...)'.<kind>]` lands as ordinary
    // `Dependency` entries with `condition` populated.
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.dependencies]
            fmt = ">=10"

            [target.'cfg(arch = "x86_64")'.dev-dependencies]
            gtest = "^1.14"
        "#,
    );
    let normal = deps_of_kind(&package, DependencyKind::Normal);
    assert_eq!(normal.len(), 1);
    assert_eq!(normal[0].name.as_str(), "fmt");
    assert_eq!(
        normal[0].condition.as_ref().map(ToString::to_string),
        Some("os = \"linux\"".to_owned()),
    );
    let dev = deps_of_kind(&package, DependencyKind::Dev);
    assert_eq!(dev.len(), 1);
    assert_eq!(
        dev[0].condition.as_ref().map(ToString::to_string),
        Some("arch = \"x86_64\"".to_owned()),
    );
}

#[test]
fn target_cfg_workspace_marker_keeps_its_condition() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.build-dependencies]
            gen = { workspace = true, targets = ["gen"] }
        "#,
    );
    let [dep] = package.dependencies.as_slice() else {
        panic!("{:?}", package.dependencies);
    };
    assert_matches!(dep.source, DependencySource::Workspace { .. });
    assert_eq!(dep.kind, DependencyKind::Build);
    assert_eq!(
        dep.condition.as_ref().map(ToString::to_string).as_deref(),
        Some("os = \"linux\"")
    );
}

#[test]
fn target_cfg_invalid_predicate_yields_clear_error() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(host_endian = "little")'.dependencies]
            fmt = ">=10"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::InvalidTargetCfg { raw, .. } => {
            assert!(raw.contains("host_endian"), "{raw}");
        }
        other => panic!("expected InvalidTargetCfg, got {other:?}"),
    }
}

#[test]
fn a_target_key_is_a_condition_in_the_cfg_form_only() {
    let package = parse_project(&format!(
        r#"{MINIMAL}
        [target.cfg]
        type = "library"

        [target.' cfg(os = "linux") '.dependencies]
        fmt = "1"
"#
    ));
    assert_eq!(package.targets[0].name.as_str(), "cfg");
    let condition = package.dependencies[0].condition.as_ref().unwrap();
    assert_eq!(condition.to_string(), r#"os = "linux""#);
    for name in [r#"cfg(os = "linux""#, r#"cfg(os = "linux")s"#] {
        let err = parse_project_err(&format!("{MINIMAL}\n[target.'{name}']\ntype = \"library\""));
        let message = err.to_string().replace('\\', "");
        assert!(message.contains(name), "{name}: {message}");
    }
}

#[test]
fn manifest_without_profile_tables_round_trips() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"
        "#,
    );
    assert!(package.profiles.is_empty());
}

#[test]
fn dev_override_is_parsed() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.dev]
            opt-level = 1
            assertions = false
        "#,
    );
    let dev_name = cabin_core::ProfileName::new("dev").unwrap();
    let dev = package.profiles.get(&dev_name).expect("dev profile parsed");
    assert!(dev.inherits.is_none());
    assert_eq!(dev.opt_level, Some(cabin_core::OptLevel::O1));
    assert_eq!(dev.assertions, Some(false));
    assert!(dev.debug.is_none());
}

#[test]
fn release_override_is_parsed_with_string_opt_level() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.release]
            opt-level = "s"
            debug = true
        "#,
    );
    let release_name = cabin_core::ProfileName::new("release").unwrap();
    let r = package.profiles.get(&release_name).unwrap();
    assert_eq!(r.opt_level, Some(cabin_core::OptLevel::S));
    assert_eq!(r.debug, Some(true));
}

#[test]
fn custom_profile_with_inherits_is_parsed() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.relwithdebinfo]
            inherits = "release"
            debug = true
        "#,
    );
    let custom = cabin_core::ProfileName::new("relwithdebinfo").unwrap();
    let p = package.profiles.get(&custom).unwrap();
    assert_eq!(
        p.inherits.as_ref().map(cabin_core::ProfileName::as_str),
        Some("release")
    );
    assert_eq!(p.debug, Some(true));
    assert!(p.opt_level.is_none());
}

#[test]
fn profile_release_accepts_cxxflags_override() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile]
            weak-frameworks = ["Metal"]

            [profile.release]
            opt-level = 3
            cxxflags = ["-march=native"]
            frameworks = ["Accelerate"]
            weak-frameworks = ["CoreHaptics"]
        "#;
    let package = parse_project(manifest);
    let release = cabin_core::ProfileName::new("release".to_owned()).expect("valid profile name");
    let prof = package.profiles.get(&release).expect("release profile");
    let build = prof.build.as_ref().expect("override build flags");
    assert_eq!(build.cxxflags, vec!["-march=native".to_owned()]);
    assert_eq!(build.frameworks, ["Accelerate"]);
    assert_eq!(build.weak_frameworks, ["CoreHaptics"]);
    assert_eq!(package.build.general.weak_frameworks, ["Metal"]);
}

#[test]
fn a_release_profile_may_hold_weak_frameworks_alone() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.release]
            weak-frameworks = ["CoreHaptics"]
        "#;
    let package = parse_project(manifest);
    let release = cabin_core::ProfileName::new("release".to_owned()).expect("valid profile name");
    let build = package.profiles[&release].build.as_ref().unwrap();
    assert_eq!(build.weak_frameworks, ["CoreHaptics"]);
    // Package metadata omits an empty table.
    assert!(!build.is_empty());
}

/// An empty list has the same effect as none, but it was declared.
#[test]
fn an_empty_list_of_flags_is_an_override() {
    let build = |line: &str| {
        let package = parse_project(&format!("{MINIMAL}\n[profile.dev]\n{line}"));
        let (_, profile) = package.profiles.into_iter().next().unwrap();
        profile.build
    };
    assert_eq!(build("debug = false"), None);
    for field in [
        "defines",
        "include-dirs",
        "cflags",
        "cxxflags",
        "ldflags",
        "link-libs",
        "frameworks",
        "weak-frameworks",
    ] {
        assert_eq!(
            build(&format!("{field} = []")),
            Some(cabin_core::ProfileFlags::default()),
            "{field}"
        );
    }
}

/// In order, and raw flags as often as given.
#[test]
fn profiles_accept_lists_of_flags() {
    let release = cabin_core::ProfileName::new("release".to_owned()).unwrap();
    for (table, named) in [("profile", None), ("profile.release", Some(release))] {
        let package = parse_project(&format!(
            r#"
            [package]
            name = "app"
            version = "0.1.0"

            [{table}]
            include-dirs = ["b", "a"]
            cflags = ["-Xclang", "-Xclang", "-a", "-Xclang"]
            cxxflags = ["-fno-rtti", "-fno-rtti", "-Wall"]
            ldflags = ["-lb", "-la", "-la", "-lb", "-lc"]
            link-libs = ["d", "c"]
            frameworks = ["D", "C"]
            weak-frameworks = ["B", "A"]
        "#
        ));
        let flags = named.map_or(&package.build.general, |name| {
            package.profiles[&name].build.as_ref().unwrap()
        });
        assert_eq!(flags.include_dirs, ["b", "a"]);
        assert_eq!(flags.cflags, ["-Xclang", "-Xclang", "-a", "-Xclang"]);
        assert_eq!(flags.cxxflags, ["-fno-rtti", "-fno-rtti", "-Wall"]);
        assert_eq!(flags.ldflags, ["-lb", "-la", "-la", "-lb", "-lc"]);
        assert_eq!(flags.link_libs, ["d", "c"]);
        assert_eq!(flags.frameworks, ["D", "C"]);
        assert_eq!(flags.weak_frameworks, ["B", "A"]);
    }
}

#[test]
fn profile_accepts_link_libs_in_base_and_cfg_tables() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile]
            link-libs = ["m"]

            [target.'cfg(family = "unix")'.profile]
            link-libs = ["pthread", "dl"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(package.build.general.link_libs, vec!["m".to_owned()]);
    let conditional = &package.build.conditional;
    assert_eq!(conditional.len(), 1);
    assert_eq!(
        conditional[0].flags.link_libs,
        vec!["pthread".to_owned(), "dl".to_owned()]
    );
}

#[test]
fn profile_accepts_frameworks_and_rejects_flag_like_ones() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "macos")'.profile]
            frameworks = ["CoreFoundation", "Security"]
        "#;
    let package = parse_project(manifest);
    assert_eq!(
        package.build.conditional[0].flags.frameworks,
        ["CoreFoundation", "Security"]
    );

    let err = parse_project_err(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile]
            frameworks = ["-Wl,-evil"]
        "#,
    );
    assert_matches!(
        err,
        ManifestError::InvalidBuildFlags(_),
        "expected InvalidBuildFlags, got {err:?}"
    );
}

#[test]
fn conditional_toolchain_reaches_the_package_and_the_root_settings() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [toolchain]
            cxx = "clang++"

            [target.'cfg(family = "unix")'.toolchain]
            cxx = "g++"
        "#;
    let parsed = parse_manifest_str(manifest).unwrap();
    let package = parsed.package.expect("package");
    let cxx = |decl: &cabin_core::ToolchainDecl| {
        decl.get(cabin_core::ToolKind::CxxCompiler)
            .map(cabin_core::ToolSpec::display)
    };
    assert_eq!(cxx(&package.toolchain.general).as_deref(), Some("clang++"));
    let conditional = &package.toolchain.conditional;
    assert_eq!(conditional.len(), 1);
    assert_eq!(cxx(&conditional[0].toolchain).as_deref(), Some("g++"));
    assert_eq!(parsed.root_settings.toolchain, package.toolchain);
}

#[test]
fn each_tool_keeps_its_condition_and_place() {
    use cabin_core::ToolKind::{Archiver, CCompiler, CxxCompiler};
    let package = parse_project(&format!(
        r#"{MINIMAL}
        [toolchain]
        cc = "clang"
        cxx = "clang++"
        ar = "llvm-ar"

        [target.'cfg(os = "windows")'.toolchain]
        ar = "lib"

        [target.'cfg(os = "freebsd")'.toolchain]

        [target.'cfg(os = "linux")'.toolchain]
        cxx = "g++"

        [target.'cfg(family = "unix")'.toolchain]
        cc = "gcc"
"#
    ));
    let tools = |decl: &cabin_core::ToolchainDecl| {
        [CCompiler, CxxCompiler, Archiver].map(|kind| decl.get(kind).cloned())
    };
    let names = |names: [&str; 3]| {
        names.map(|name| (!name.is_empty()).then(|| cabin_core::ToolSpec::Name(name.to_owned())))
    };
    let toolchain = &package.toolchain;
    assert_eq!(
        tools(&toolchain.general),
        names(["clang", "clang++", "llvm-ar"])
    );
    let conditional: Vec<_> = toolchain
        .conditional
        .iter()
        .map(|it| (it.condition.to_string(), tools(&it.toolchain)))
        .collect();
    assert_eq!(
        conditional,
        [
            (r#"os = "windows""#.to_owned(), names(["", "", "lib"])),
            (r#"os = "linux""#.to_owned(), names(["", "g++", ""])),
            (r#"family = "unix""#.to_owned(), names(["gcc", "", ""])),
        ]
    );
}

#[test]
fn a_tool_must_have_a_name() {
    for table in ["toolchain", "target.'cfg(os = \"linux\")'.toolchain"] {
        for tool in ["cc", "cxx", "ar"] {
            for name in ["", "  "] {
                assert_matches!(
                    parse_project_err(&format!("{MINIMAL}\n[{table}]\n{tool} = \"{name}\"")),
                    ManifestError::EmptyToolSpec,
                    "{table} {tool} {name:?}"
                );
            }
        }
    }
}

#[test]
fn target_named_profile_overlays_accept_valid_undeclared_names() {
    for (key, expected) in [
        ("dev", "dev"),
        ("release", "release"),
        ("static", "static"),
        ("release-lto", "release-lto"),
        ("'release.lto'", "release.lto"),
        ("cflags", "cflags"),
    ] {
        let manifest = format!(
            r#"
                [package]
                name = "app"
                version = "0.1.0"

                [target.'cfg(os = "linux")'.profile.{key}]
                ldflags = ["-{expected}"]
            "#
        );
        let package = parse_project(&manifest);
        let conditional = &package.build.conditional;
        assert_eq!(conditional.len(), 1, "overlay key {key}");
        assert_eq!(
            conditional[0]
                .profile
                .as_ref()
                .map(cabin_core::ProfileName::as_str),
            Some(expected),
            "overlay key {key}",
        );
        assert_eq!(
            conditional[0].flags.ldflags,
            vec![format!("-{expected}")],
            "overlay key {key}",
        );
    }
}

#[test]
fn target_named_profile_overlay_accepts_all_array_fields() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.profile.release]
            defines = ["LINUX_RELEASE"]
            include-dirs = ["include/linux-release"]
            cflags = ["-fno-plt"]
            cxxflags = ["-fno-semantic-interposition"]
            ldflags = ["-Wl,--as-needed"]
            link-libs = ["pthread", "dl"]
            frameworks = ["Security"]
            weak-frameworks = ["CoreHaptics"]
        "#,
    );
    let overlay = &package.build.conditional[0];
    assert_eq!(
        overlay
            .profile
            .as_ref()
            .map(cabin_core::ProfileName::as_str),
        Some("release"),
    );
    assert_eq!(overlay.flags.defines, vec!["LINUX_RELEASE"]);
    assert_eq!(
        overlay.flags.include_dirs,
        vec![camino::Utf8PathBuf::from("include/linux-release")],
    );
    assert_eq!(overlay.flags.cflags, vec!["-fno-plt"]);
    assert_eq!(overlay.flags.cxxflags, vec!["-fno-semantic-interposition"],);
    assert_eq!(overlay.flags.ldflags, vec!["-Wl,--as-needed"]);
    assert_eq!(overlay.flags.link_libs, vec!["pthread", "dl"]);
    assert_eq!(overlay.flags.frameworks, ["Security"]);
    assert_eq!(overlay.flags.weak_frameworks, ["CoreHaptics"]);
}

#[test]
fn target_general_and_named_profile_layers_compose() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.profile]
            ldflags = ["general"]

            [target.'cfg(os = "linux")'.profile.release]
            ldflags = ["named"]
        "#,
    );
    assert_eq!(package.build.conditional.len(), 2);
    assert!(package.build.conditional[0].profile.is_none());
    assert_eq!(package.build.conditional[0].flags.ldflags, vec!["general"],);
    assert_eq!(
        package.build.conditional[1]
            .profile
            .as_ref()
            .map(cabin_core::ProfileName::as_str),
        Some("release"),
    );
    assert_eq!(package.build.conditional[1].flags.ldflags, vec!["named"]);
}

#[test]
fn target_profile_tables_preserve_manifest_order() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.profile.release]
            ldflags = ["linux"]

            [target.'cfg(arch = "x86_64")'.profile.release]
            ldflags = ["x86_64"]
        "#,
    );
    let ldflags: Vec<&str> = package
        .build
        .conditional
        .iter()
        .map(|layer| layer.flags.ldflags[0].as_str())
        .collect();
    assert_eq!(ldflags, vec!["linux", "x86_64"]);
}

#[test]
fn target_named_profile_overlay_rejects_invalid_profile_name() {
    let err = parse_project_err(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(os = "linux")'.profile.'bad/name']
            ldflags = ["bad"]
        "#,
    );
    assert_matches!(err, ManifestError::InvalidProfileName(_));
}

#[test]
fn the_message_on_inheritance_quotes_the_names_in_its_tables() {
    let err = parse_project_err(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target."cfg(os = \"ci's\")".profile.'release.lto']
            inherits = "release"
        "#,
    );
    let message = err.to_string();
    let mut tables = Vec::new();
    let mut rest = message.as_str();
    while let Some((_, header)) = rest.split_once('[') {
        // Two brackets, as around an array of tables, leave one in the key.
        let (key, after) = header.split_once(']').unwrap();
        tables.push(dotted_key(key));
        rest = after;
    }
    for table in [
        &["profile", "release.lto"][..],
        &["target", "cfg(os = \"ci's\")", "profile", "release.lto"],
    ] {
        assert!(tables.iter().any(|one| one == table), "{message}");
    }
}

#[test]
fn target_named_profile_overlay_rejects_definition_and_unknown_fields() {
    let cases = [
        (
            r#"inherits = "release""#,
            "`inherits` is not allowed",
            "profile inheritance must be defined by `[profile.release-lto]`",
        ),
        (
            "debug = false",
            "`debug` is not allowed",
            "may only contain array flag fields",
        ),
        (
            r#"opt-level = "z""#,
            "`opt-level` is not allowed",
            "may only contain array flag fields",
        ),
        (
            "assertions = false",
            "`assertions` is not allowed",
            "may only contain array flag fields",
        ),
        (
            r#"toolchain = { cxx = "clang++" }"#,
            "`toolchain` is not allowed",
            "may only contain array flag fields",
        ),
        (
            r#"foo = ["bar"]"#,
            "unknown field `foo`",
            "supported fields are defines, include-dirs, cflags, cxxflags, ldflags, link-libs, frameworks, and weak-frameworks",
        ),
    ];

    for (field, expected, help) in cases {
        let manifest = format!(
            r#"
                [package]
                name = "app"
                version = "0.1.0"

                [target.'cfg(os = "linux")'.profile.release-lto]
                {field}
            "#
        );
        let message = parse_project_err(&manifest).to_string();
        assert!(message.contains(expected), "{message}");
        assert!(message.contains(help), "{message}");
        assert!(
            message.contains(r#"[target.'cfg(os = "linux")'.profile.release-lto]"#),
            "{message}",
        );
    }
}

#[test]
fn a_conditional_flag_of_the_wrong_type_names_its_condition() {
    for table in ["profile", "profile.dev"] {
        for value in ["defines = 1", "link-libs = [1]"] {
            let err = parse_project_err(&format!(
                r#"{MINIMAL}
        [target.'cfg(os = "linux")'.profile]
        cflags = ["-g"]

        [target.'cfg(family = "windows")'.{table}]
        {value}
"#
            ));
            assert_matches!(
                err,
                ManifestError::InvalidConditionalTargetTable { raw, .. }
                    if raw == r#"cfg(family = "windows")"#,
                "{table} {value}"
            );
        }
    }
}

#[test]
fn profile_is_not_a_cfg_key() {
    let err = parse_project_err(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(profile = "release")'.profile]
            ldflags = ["bad"]
        "#,
    );
    assert_matches!(err, ManifestError::InvalidTargetCfg { .. });
    assert!(err.to_string().contains("profile"));
}

#[test]
fn feature_cfg_on_profile_table_is_accepted() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [features]
            single-threaded = []

            [target.'cfg(feature = "single-threaded")'.profile]
            defines = ["SQLITE_THREADSAFE=0"]
        "#;
    let package = parse_project(manifest);
    let conditional = &package.build.conditional;
    assert_eq!(conditional.len(), 1);
    assert!(conditional[0].condition.references_feature());
    assert_eq!(
        conditional[0].flags.defines,
        vec!["SQLITE_THREADSAFE=0".to_owned()]
    );
}

/// A test of an undeclared feature is always false, so it is a mistake
/// wherever it stands.  `default` is on unless it is turned off.
#[test]
fn a_condition_can_test_declared_features_only() {
    let manifest = |condition: &str| {
        format!(
            r#"
            [package]
            name = "app"
            version = "0.1.0"

            [features]
            simd = []

            [target.'cfg(arch = "x86_64")'.profile]
            defines = ["FIRST"]

            [target.'cfg({condition})'.profile]
            defines = ["SIMD"]
        "#
        )
    };
    parse_project(&manifest(r#"not(feature = "default")"#));
    for undeclared in [
        r#"feature = "smid""#,
        r#"not(feature = "smid")"#,
        r#"any(os = "linux", all(feature = "simd", feature = "smid"))"#,
    ] {
        assert_matches!(
            parse_project_err(&manifest(undeclared)),
            ManifestError::UndeclaredFeatureCondition { condition, feature }
                if condition == undeclared && feature == "smid"
        );
    }
}

#[test]
fn feature_cfg_on_dependency_table_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(feature = "simd")'.dependencies]
            simdlib = { path = "../simdlib" }
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::FeatureConditionNotAllowedHere { table, .. } => {
            assert_eq!(table, "dependencies");
        }
        other => panic!("expected FeatureConditionNotAllowedHere, got {other:?}"),
    }
}

#[test]
fn compiler_cfg_on_profile_table_is_accepted() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(all(cxx = "clang", cxx_version = ">=18"))'.profile]
            cxxflags = ["-stdlib=libc++"]
        "#;
    let package = parse_project(manifest);
    let conditional = &package.build.conditional;
    assert_eq!(conditional.len(), 1);
    assert!(conditional[0].condition.references_compiler());
    assert_eq!(
        conditional[0].condition.to_string(),
        r#"all(cxx = "clang", cxx_version = ">=18")"#
    );
    assert_eq!(
        conditional[0].flags.cxxflags,
        vec!["-stdlib=libc++".to_owned()]
    );
}

#[test]
fn compiler_cfg_on_dependency_table_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(cxx = "clang")'.dependencies]
            fmt = { path = "../fmt" }
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::CompilerConditionNotAllowedHere { table, .. } => {
            assert_eq!(table, "dependencies");
        }
        other => panic!("expected CompilerConditionNotAllowedHere, got {other:?}"),
    }
}

#[test]
fn compiler_cfg_on_dev_dependency_table_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(cc = "gcc")'.dev-dependencies]
            catch2 = { path = "../catch2" }
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::CompilerConditionNotAllowedHere { table, .. } => {
            assert_eq!(table, "dev-dependencies");
        }
        other => panic!("expected CompilerConditionNotAllowedHere, got {other:?}"),
    }
}

#[test]
fn compiler_cfg_on_toolchain_table_is_rejected() {
    // Circular by construction: the toolchain table picks the
    // compiler, so it cannot itself be gated on the detected one.
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [target.'cfg(cxx_version = ">=18")'.toolchain]
            cxx = "clang++"
        "#;
    let err = parse_project_err(manifest);
    match err {
        ManifestError::CompilerConditionNotAllowedHere { table, .. } => {
            assert_eq!(table, "toolchain");
        }
        other => panic!("expected CompilerConditionNotAllowedHere, got {other:?}"),
    }
}

#[test]
fn feature_cfg_on_workspace_root_toolchain_is_rejected() {
    // A pure workspace root (no [package]) never reaches
    // project_from_raw but still captures conditional toolchain
    // settings, so the feature-cfg check must reject them here too.
    let manifest = r#"
            [workspace]
            members = ["a"]

            [target.'cfg(feature = "fast")'.toolchain]
            cxx = "clang++"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::FeatureConditionNotAllowedHere { table, .. } => {
            assert_eq!(table, "toolchain");
        }
        other => panic!("expected FeatureConditionNotAllowedHere, got {other:?}"),
    }
}

#[test]
fn invalid_link_lib_name_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile]
            link-libs = ["-levil"]
        "#;
    let err = parse_project_err(manifest);
    assert_matches!(
        err,
        ManifestError::InvalidBuildFlags(_),
        "expected InvalidBuildFlags, got {err:?}"
    );
}

#[test]
fn unknown_profile_field_is_rejected() {
    // Generic coverage for `deny_unknown_fields` on
    // `[profile.<name>]`.  The field name is intentionally a
    // sentinel so this test is not pinned to a specific
    // hypothetical knob.
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.release]
            not-a-real-key = "x"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(err, ManifestError::Toml(_));
    let msg = err.to_string();
    assert!(msg.contains("not-a-real-key"), "{msg}");
}

#[test]
fn invalid_opt_level_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.release]
            opt-level = "fast"
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid opt-level"), "{msg}");
}

#[test]
fn invalid_profile_name_is_rejected() {
    let manifest = r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile.".release"]
            opt-level = 0
        "#;
    let err = parse_manifest_str(manifest).unwrap_err();
    match err {
        ManifestError::InvalidProfileName(err) => {
            assert_eq!(err.value, ".release");
        }
        other => panic!("expected InvalidProfileName, got {other:?}"),
    }
}

#[test]
fn invalid_inherits_names_the_broken_rule() {
    let manifest = r#"[package]
name = "app"
version = "0.1.0"

[profile.ci]
inherits = "release."
"#;
    let err = parse_manifest_str(manifest).unwrap_err();
    assert_matches!(
        &err,
        ManifestError::InvalidInheritedProfileName { profile, source }
            if profile == "ci" && source.value == "release."
    );
    assert!(err.to_string().contains("must not end with `.`"), "{err}");
}

#[test]
fn profile_names_windows_would_alias_are_rejected() {
    // Each name would build into a directory Windows aliases or
    // reserves, wherever the manifest is parsed.
    for (table, value) in [
        ("[profile.'dev.']\ninherits = \"dev\"", "dev."),
        ("[profile.'fast..']\ninherits = \"release\"", "fast.."),
        ("[profile.NUL]\ninherits = \"dev\"", "NUL"),
        ("[profile.'com1.fast']\ninherits = \"dev\"", "com1.fast"),
        (
            "[target.'cfg(os = \"linux\")'.profile.'release.']\nldflags = []",
            "release.",
        ),
    ] {
        let manifest = format!(
            r#"[package]
name = "app"
version = "0.1.0"

{table}
"#
        );
        match parse_manifest_str(&manifest).unwrap_err() {
            ManifestError::InvalidProfileName(err) => assert_eq!(err.value, value),
            other => panic!("expected InvalidProfileName for {value:?}, got {other:?}"),
        }
    }
}

#[test]
fn workspace_dependency_kind_is_preserved() {
    // The `workspace = true` opt-in is only valid inside a
    // package-dep section; the kind on the resulting
    // `Dependency` matches the section it was declared in.
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [dependencies]
            fmt = { workspace = true }

            [dev-dependencies]
            gtest = { workspace = true }
        "#,
    );
    let deps = deps_of_kind(&package, DependencyKind::Normal);
    assert_eq!(deps.len(), 1);
    assert_matches!(deps[0].source, DependencySource::Workspace { .. });
    let deps = deps_of_kind(&package, DependencyKind::Dev);
    assert_eq!(deps.len(), 1);
    assert_matches!(deps[0].source, DependencySource::Workspace { .. });
}

// ---------------------------------------------------------------
// [build] compiler-wrapper parsing
// ---------------------------------------------------------------

#[test]
fn build_parses_compiler_wrapper() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = "ccache"
        "#,
    );
    assert_eq!(
        package.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Name("ccache".into()),
        })
    );
}

#[test]
fn build_accepts_none_to_explicitly_disable() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = "none"
        "#,
    );
    assert_eq!(
        package.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Disabled)
    );
}

#[test]
fn build_parses_sccache_compiler_wrapper() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = "sccache"
        "#,
    );
    assert_eq!(
        package.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Name("sccache".into()),
        })
    );
}

#[test]
fn build_accepts_compiler_wrapper_path() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = "/opt/bin/icecc"
        "#,
    );
    assert_eq!(
        package.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Path(Utf8PathBuf::from("/opt/bin/icecc")),
        })
    );
}

#[test]
fn empty_build_compiler_wrapper_value_is_rejected() {
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = ""
        "#,
    )
    .unwrap_err();
    match err {
        ManifestError::InvalidCompilerWrapper { source, .. } => {
            assert_matches!(source, cabin_core::CompilerWrapperParseError::Empty);
        }
        other => panic!("expected InvalidCompilerWrapper, got {other:?}"),
    }
}

#[test]
fn whitespace_build_compiler_wrapper_value_is_rejected() {
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [build]
            compiler-wrapper = "   "
        "#,
    )
    .unwrap_err();
    assert_matches!(
        err,
        ManifestError::InvalidCompilerWrapper {
            source: cabin_core::CompilerWrapperParseError::Empty,
            ..
        }
    );
}

#[test]
fn build_compiler_wrapper_does_not_alter_profile_flags() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [profile]
            defines = ["FOO=1"]

            [build]
            compiler-wrapper = "ccache"
        "#,
    );
    assert_eq!(package.build.general.defines, vec!["FOO=1".to_owned()]);
    assert_eq!(
        package.compiler_wrapper,
        Some(cabin_core::CompilerWrapperRequest::Use {
            wrapper: cabin_core::ToolSpec::Name("ccache".into()),
        })
    );
}

// ---------------------------------------------------------------
// [patch] table parsing
// ---------------------------------------------------------------

#[test]
fn patch_table_parses_local_path_entry() {
    let package = parse_project(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [patch]
            fmt = { path = "../fmt" }
        "#,
    );
    let entries = &package.patches.entries;
    assert_eq!(entries.len(), 1);
    let key = cabin_core::PackageName::new("fmt").unwrap();
    match entries.get(&key) {
        Some(cabin_core::PatchSource::Path { path }) => {
            assert_eq!(path, &Utf8PathBuf::from("../fmt"));
        }
        other => panic!("expected Path patch, got {other:?}"),
    }
}

#[test]
fn patch_table_rejects_unknown_field_via_serde() {
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [patch]
            fmt = { branch = "main" }
        "#,
    )
    .unwrap_err();
    // `deny_unknown_fields` on the row catches this.
    assert_matches!(err, ManifestError::Toml(_));
}

#[test]
fn patch_table_rejects_empty_path() {
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [patch]
            fmt = { path = "" }
        "#,
    )
    .unwrap_err();
    match err {
        ManifestError::InvalidPatch { package, source } => {
            assert_eq!(package, "fmt");
            assert_matches!(
                source,
                cabin_core::PatchValidationError::MissingSource { .. }
            );
        }
        other => panic!("expected InvalidPatch, got {other:?}"),
    }
}

#[test]
fn patch_table_rejects_invalid_package_name() {
    // Two slashes exceed the scoped `<scope>/<name>` form.
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [patch]
            "evil/na/me" = { path = "../fmt" }
        "#,
    )
    .unwrap_err();
    // Goes through the shared PackageName validator.
    let message = err.to_string();
    assert!(
        message.contains("evil/na/me"),
        "expected the offending name in the error, got: {message}"
    );
}

#[test]
fn patch_table_accepts_scoped_package_key() {
    let package = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [patch]
            "fmtlib/fmt" = { path = "../fmt" }
        "#,
    )
    .unwrap()
    .package
    .unwrap();
    let key = cabin_core::PackageName::new("fmtlib/fmt").unwrap();
    assert!(package.patches.entries.contains_key(&key));
}

/// A manifest that still carries the removed table is refused, with a
/// package or as a pure workspace root, whatever the table holds: the
/// build would otherwise fetch and compile what it asks to take from
/// the system.
#[test]
fn the_removed_system_provided_table_is_refused() {
    for manifest in [
        r#"
            [package]
            name = "app"
            version = "0.1.0"

            [system-provided."acme/zlib"]
            pkg-config = "zlib"
        "#,
        r#"
            [workspace]
            members = ["app"]

            [system-provided]
            anything = 1
        "#,
    ] {
        let err = parse_manifest_str(manifest).unwrap_err();
        assert_matches!(err, ManifestError::SystemProvidedRemoved);
    }
}

#[test]
fn unknown_package_field_is_rejected() {
    // Generic coverage that any unrecognized field on
    // `[package]` is rejected by serde's `deny_unknown_fields`.
    let err = parse_manifest_str(
        r#"
            [package]
            name = "app"
            version = "0.1.0"
            not-a-real-key = "x"
        "#,
    )
    .unwrap_err();
    match err {
        ManifestError::Toml(source) => {
            let message = source.to_string();
            assert!(
                message.contains("unknown field"),
                "unexpected error: {message}"
            );
        }
        other => panic!("expected TOML parse error, got {other:?}"),
    }
}

#[test]
fn package_standard_field_accepts_workspace_marker() {
    let parsed = parse_manifest_str(
        r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = { workspace = true }
"#,
    )
    .unwrap();
    let pkg = parsed.package.unwrap();
    assert_eq!(
        pkg.language.cxx_standard,
        Some(cabin_core::StandardDeclaration::Workspace)
    );
    assert_eq!(pkg.language.c_standard, None);
}

#[test]
fn workspace_false_standard_marker_is_rejected() {
    let err = parse_manifest_str(
        r#"[package]
name = "demo"
version = "0.1.0"
c-standard = { workspace = false }
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("workspace = false"),
        "unexpected: {err}"
    );
}

#[test]
fn standard_marker_with_extra_keys_is_rejected() {
    let err = parse_manifest_str(
        r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = { workspace = true, value = "c++20" }
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("unknown field"),
        "unexpected: {err}"
    );
}

#[test]
fn standard_marker_on_target_field_is_rejected() {
    let err = parse_manifest_str(
        r#"[package]
name = "demo"
version = "0.1.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = { workspace = true }
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("[package]-level"),
        "unexpected: {err}"
    );
}

#[test]
fn workspace_false_standard_marker_on_target_reports_disabled_not_target() {
    let err = parse_manifest_str(
        r#"[package]
name = "demo"
version = "0.1.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = { workspace = false }
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("workspace = false"),
        "unexpected: {err}"
    );
}

const STANDARD_FIELDS: [&str; 4] = [
    "c-standard",
    "cxx-standard",
    "interface-c-standard",
    "interface-cxx-standard",
];

/// Only `[package]` inherits from `[workspace]`, and `false` says nothing
/// anywhere.
#[test]
fn a_standard_marker_is_true_and_stands_in_the_package() {
    let manifest = |package: &str, target: &str| {
        format!(
            r#"{MINIMAL}
        {package}

        [target.lib]
        type = "library"
        {target}
"#
        )
    };
    for field in STANDARD_FIELDS {
        let inherited = format!("{field} = {{ workspace = true }}");
        let package = parse_project(&manifest(&inherited, ""));
        assert_eq!(package.workspace_marker_field(), Some(field));
        let err = parse_project_err(&manifest("", &inherited));
        assert!(err.to_string().contains("[package]"), "{err}");
        assert_matches!(
            err,
            ManifestError::WorkspaceStandardOnTarget { target, field: named }
                if target == "lib" && named == field
        );

        let disabled = format!("{field} = {{ workspace = false }}");
        for manifest in [manifest(&disabled, ""), manifest("", &disabled)] {
            let err = parse_project_err(&manifest);
            assert!(err.to_string().contains("workspace = false"), "{err}");
            assert_matches!(
                err,
                ManifestError::WorkspaceStandardExplicitlyDisabled { field: named }
                    if named == field,
                "{manifest}"
            );
        }
    }
}

#[test]
fn workspace_table_standard_fields_parse_into_typed_defaults() {
    let parsed = parse_manifest_str(
        r#"[workspace]
members = ["packages/*"]
c-standard = "c11"
cxx-standard = "c++20"
"#,
    )
    .unwrap();
    let ws = parsed.workspace.unwrap();
    assert_eq!(ws.standards.c_standard, Some(cabin_core::CStandard::C11));
    assert_eq!(
        ws.standards.cxx_standard,
        Some(cabin_core::CxxStandard::Cxx20)
    );
    assert_eq!(ws.standards.interface_c_standard, None);
    assert_eq!(ws.standards.interface_cxx_standard, None);
}

#[test]
fn workspace_table_invalid_standard_value_is_rejected() {
    let err = parse_manifest_str(
        r#"[workspace]
members = ["packages/*"]
cxx-standard = "c++2x"
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("unknown C++ standard"),
        "unexpected: {err}"
    );
}

#[test]
fn workspace_table_marker_valued_standard_field_is_rejected() {
    // The root is the definition site; the opt-in marker is not a
    // value there.  Surfaces via the generic TOML type error.
    let err = parse_manifest_str(
        r#"[workspace]
members = ["packages/*"]
cxx-standard = { workspace = true }
"#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("expected a string"),
        "unexpected: {err}"
    );
}

const UPSTREAM: &str = r#"
        [package]
        name = "zlib"
        version = "1.3.1"

        [package.upstream]
        url = "https://example.com/zlib-1.3.1.tar.gz"
        checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
        format = "tar.gz"
        strip-prefix = "zlib-1.3.1"

        [[package.upstream.copy]]
        from = "scripts/zconf.h.prebuilt"
        to = "zconf.h"
    "#;

#[test]
fn package_upstream_is_parsed() {
    let package = parse_project(UPSTREAM);
    let upstream = package.upstream.expect("upstream parsed");
    assert_eq!(
        upstream.url().as_str(),
        "https://example.com/zlib-1.3.1.tar.gz"
    );
    assert_eq!(
        upstream.checksum().as_str(),
        "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
    );
    assert_eq!(
        upstream.checksum().hex(),
        "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
    );
    assert_eq!(upstream.format(), cabin_core::UpstreamFormat::TarGz);
    assert_eq!(upstream.strip_prefix(), Some("zlib-1.3.1"));
    assert_eq!(upstream.copies().len(), 1);
    assert_eq!(
        upstream.copies()[0].from(),
        Utf8PathBuf::from("scripts/zconf.h.prebuilt")
    );
    assert_eq!(upstream.copies()[0].to(), Utf8PathBuf::from("zconf.h"));
}

#[test]
fn package_upstream_copies_keep_their_order() {
    let copy = |from: &str, to: &str| {
        format!(
            "\n        [[package.upstream.copy]]\n        from = \"{from}\"\n        to = \"{to}\"\n"
        )
    };
    let package = parse_project(&format!(
        "{UPSTREAM}{}{}",
        copy("zconf.h", "include/zconf.h"),
        copy("a.in", "a.h")
    ));
    let upstream = package.upstream.unwrap();
    let copies: Vec<_> = upstream
        .copies()
        .iter()
        .map(|copy| (copy.from().as_str(), copy.to().as_str()))
        .collect();
    assert_eq!(
        copies,
        [
            ("scripts/zconf.h.prebuilt", "zconf.h"),
            ("zconf.h", "include/zconf.h"),
            ("a.in", "a.h"),
        ]
    );
}

#[test]
fn package_include_is_parsed() {
    let package = parse_project(&MINIMAL.replace(
        "version = \"0.1.0\"",
        "version = \"0.1.0\"\ninclude = [\"include\", \"src/lib.cc\"]",
    ));
    assert_eq!(
        package.include,
        [
            Utf8PathBuf::from("include"),
            Utf8PathBuf::from("src/lib.cc")
        ]
    );
}

#[test]
fn package_include_rejects_non_canonical_paths() {
    for path in [
        "../escape",
        "/abs",
        "a/./b",
        "src/",
        "inc\\lude",
        "src/*.cc",
    ] {
        let err = parse_project_err(&MINIMAL.replace(
            "version = \"0.1.0\"",
            &format!("version = \"0.1.0\"\ninclude = ['{path}']"),
        ));
        assert_matches!(
            &err,
            ManifestError::InvalidInclude { .. },
            "{path:?}: {err:?}"
        );
    }
}

#[test]
fn package_without_upstream_has_none() {
    assert!(parse_project(MINIMAL).upstream.is_none());
}

#[test]
fn package_upstream_patches_are_parsed_in_order() {
    let package = parse_project(&UPSTREAM.replace(
        "strip-prefix = \"zlib-1.3.1\"",
        "strip-prefix = \"zlib-1.3.1\"\n        patches = [\"patches/0001-fix-msvc-build.patch\", \
         \"patches/0002-portability.patch\"]",
    ));
    let upstream = package.upstream.expect("upstream parsed");
    assert_eq!(
        upstream.patches(),
        [
            Utf8PathBuf::from("patches/0001-fix-msvc-build.patch"),
            Utf8PathBuf::from("patches/0002-portability.patch"),
        ]
    );
}

#[test]
fn package_upstream_rejects_unsafe_patch_paths() {
    for path in ["../escape.patch", "/abs.patch", "patches\\a.patch"] {
        let err = parse_project_err(&UPSTREAM.replace(
            "format = \"tar.gz\"",
            &format!(
                "format = \"tar.gz\"\n        patches = [\"{}\"]",
                path.replace('\\', "\\\\")
            ),
        ));
        assert_matches!(
            &err,
            ManifestError::Upstream {
                source: cabin_core::UpstreamError::UnsafePatchPath { .. }
            },
            "{path:?}: {err:?}"
        );
    }
}

#[test]
fn package_upstream_rejects_patch_conflicting_with_copy_path() {
    let err = parse_project_err(&UPSTREAM.replace(
        "format = \"tar.gz\"",
        "format = \"tar.gz\"\n        patches = [\"zconf.h\"]",
    ));
    assert_matches!(
        &err,
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::ConflictingPatchPath { .. }
        }
    );
}

#[test]
fn package_upstream_empty_files_are_parsed_in_order() {
    let package = parse_project(&UPSTREAM.replace(
        "strip-prefix = \"zlib-1.3.1\"",
        "strip-prefix = \"zlib-1.3.1\"\n        empty-files = [\"cabin/config.h\", \"zlib_export.h\"]",
    ));
    let upstream = package.upstream.expect("upstream parsed");
    assert_eq!(
        upstream.empty_files(),
        [
            Utf8PathBuf::from("cabin/config.h"),
            Utf8PathBuf::from("zlib_export.h"),
        ]
    );
    assert!(
        parse_project(UPSTREAM)
            .upstream
            .unwrap()
            .empty_files()
            .is_empty()
    );
}

#[test]
fn package_upstream_rejects_bad_empty_files() {
    let err = |entry: &str| {
        parse_project_err(&UPSTREAM.replace(
            "format = \"tar.gz\"",
            &format!("format = \"tar.gz\"\n        empty-files = [{entry}]"),
        ))
    };
    assert_matches!(
        err("\"../escape.h\""),
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::UnsafeEmptyFilePath { .. }
        }
    );
    for entry in ["\"zconf.h\"", "\"Scripts/zconf.h.prebuilt\""] {
        assert_matches!(
            err(entry),
            ManifestError::Upstream {
                source: cabin_core::UpstreamError::ConflictingEmptyFilePath { .. }
            },
            "{entry}"
        );
    }
}

#[test]
fn package_upstream_copy_fill_reads_both_toml_spellings() {
    use cabin_core::upstream::FillValue;
    let inline = parse_project(&UPSTREAM.replace(
        "to = \"zconf.h\"",
        "to = \"zconf.h\"\n        fill = { Z_VERSION = \"1.3.1\", Z_HAVE_UNISTD = true, Z_SOLO = false }",
    ));
    let table = parse_project(&UPSTREAM.replace(
        "to = \"zconf.h\"",
        "to = \"zconf.h\"\n\n        [package.upstream.copy.fill]\n        Z_SOLO = false\n        \
         Z_VERSION = \"1.3.1\"\n        Z_HAVE_UNISTD = true",
    ));
    let fill = inline.upstream.as_ref().unwrap().copies()[0].fill().clone();
    assert_eq!(
        fill.into_iter().collect::<Vec<_>>(),
        [
            ("Z_HAVE_UNISTD".to_owned(), FillValue::Bool(true)),
            ("Z_SOLO".to_owned(), FillValue::Bool(false)),
            ("Z_VERSION".to_owned(), FillValue::String("1.3.1".into())),
        ]
    );
    assert_eq!(inline.upstream, table.upstream);
}

/// See [`cabin_core::table`].  Each array fits the fields as they are
/// declared today, so only the rule itself refuses it.
#[test]
fn an_array_is_no_table() {
    let package = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nc-standard = \"c11\"\n";
    for table in [
        r#"workspace = [["1.0.0"]]"#,
        r#"workspace.package = ["1.0.0"]"#,
        r#"build = ["ccache"]"#,
        r#"toolchain = ["gcc"]"#,
        "standard-header-shadowing = [[]]",
        r#"profile.dev = ["release"]"#,
        r#"patch."acme/fmt" = ["../fmt"]"#,
        r#"target.demo = ["library", ["main.c"], [], [], [], [], [], "c11", "c++17", "c11", "c++17", true, "demo", {}, "off", false, true]"#,
        "target.'cfg(os = \"linux\")' = [{}]",
        "target.'cfg(os = \"linux\")'.toolchain = [\"gcc\"]",
    ] {
        let err = parse_project_err(&format!("{table}\n{package}")).to_string();
        assert!(err.contains("invalid type: sequence"), "{table}: {err}");
    }
    let err = parse_project_err(r#"package = ["demo", "0.1.0"]"#).to_string();
    assert!(err.contains("invalid type: sequence"), "{err}");
}

/// `[package.upstream]` and each copy step are tables: an array would
/// be read positionally, and an older Cabin, which knows other fields,
/// would read it differently (ignoring `fill`, or taking `empty-files`
/// for `copy`).
#[test]
fn package_upstream_and_its_copy_steps_must_be_tables() {
    let copy = UPSTREAM.replace(
        "\n        [[package.upstream.copy]]\n        from = \"scripts/zconf.h.prebuilt\"\n        \
         to = \"zconf.h\"\n",
        "        copy = [[\"zconf.h.in\", \"zconf.h\", { Z = \"1\" }]]\n",
    );
    let upstream = r#"
        [package]
        name = "zlib"
        version = "1.3.1"
        upstream = [
            "https://example.com/zlib-1.3.1.zip",
            "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
            "zip", "zlib-1.3.1", [], [], [{ from = "zconf.h.in", to = "zconf.h" }],
        ]
    "#;
    for manifest in [copy.as_str(), upstream] {
        let err = parse_project_err(manifest);
        assert!(
            err.to_string().contains("expected a table"),
            "unexpected: {err}"
        );
    }
}

#[test]
fn package_upstream_copy_fill_rejects_invalid_tables() {
    let with_fill = |fill: &str| {
        parse_project_err(&UPSTREAM.replace(
            "to = \"zconf.h\"",
            &format!("to = \"zconf.h\"\n        fill = {fill}"),
        ))
    };
    let too_many = (0..65)
        .map(|i| format!("K{i} = true"))
        .collect::<Vec<_>>()
        .join(", ");
    for (fill, expected) in [
        ("{}", "empty `fill` table"),
        ("{ \"Z-VERSION\" = \"1\" }", "must be a C identifier"),
        (&format!("{{ {too_many} }}"), "too many `fill` keys (65)"),
        (
            &format!("{{ Z = \"{}\" }}", "v".repeat(129)),
            "must be at most 128 bytes",
        ),
        ("{ Z = 1 }", "expected a string or a boolean"),
    ] {
        let err = with_fill(fill);
        assert!(err.to_string().contains(expected), "{fill}: {err}");
    }
}

#[test]
fn package_upstream_zip_without_strip_prefix_or_copies() {
    let package = parse_project(
        r#"
        [package]
        name = "miniz"
        version = "3.1.2"

        [package.upstream]
        url = "https://example.com/miniz-3.1.2.zip"
        checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
        format = "zip"
    "#,
    );
    let upstream = package.upstream.expect("upstream parsed");
    assert_eq!(upstream.format(), cabin_core::UpstreamFormat::Zip);
    assert_eq!(upstream.strip_prefix(), None);
    assert!(upstream.copies().is_empty());
}

#[test]
fn package_upstream_rejects_http_url() {
    let err = parse_project_err(&UPSTREAM.replace("https://", "http://"));
    assert_matches!(
        &err,
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::InsecureUrl { .. }
        }
    );
}

#[test]
fn package_upstream_rejects_url_credentials() {
    let err =
        parse_project_err(&UPSTREAM.replace("https://example.com", "https://u:p@example.com"));
    assert_matches!(
        &err,
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::UrlWithCredentials { .. }
        }
    );
}

#[test]
fn package_upstream_rejects_bad_checksums() {
    for replacement in [
        // A bare digest without the algorithm prefix.
        "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
        "sha256:deadbeef",
        "sha512:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
        "sha256:9A93B2B7DFDAC77CEBA5A558A580E74667DD6FEDE4585B91EEFB60F03B72DF23",
    ] {
        let err = parse_project_err(&UPSTREAM.replace(
            "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
            replacement,
        ));
        assert_matches!(
            &err,
            ManifestError::Upstream {
                source: cabin_core::UpstreamError::InvalidChecksum(_)
            },
            "{replacement}: {err:?}"
        );
    }
}

#[test]
fn package_upstream_rejects_unsupported_format() {
    let err = parse_project_err(&UPSTREAM.replace("format = \"tar.gz\"", "format = \"tar.xz\""));
    assert_matches!(
        &err,
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::UnsupportedFormat { .. }
        }
    );
}

#[test]
fn package_upstream_rejects_missing_format() {
    // `format` is required: the archive format is declared, never
    // inferred from the URL.
    let err = parse_project_err(&UPSTREAM.replace("format = \"tar.gz\"\n", ""));
    assert!(
        err.to_string().contains("missing field `format`"),
        "{err:?}"
    );
}

#[test]
fn package_upstream_rejects_multi_component_strip_prefix() {
    let err = parse_project_err(
        &UPSTREAM.replace("strip-prefix = \"zlib-1.3.1\"", "strip-prefix = \"a/b\""),
    );
    assert_matches!(
        &err,
        ManifestError::Upstream {
            source: cabin_core::UpstreamError::InvalidStripPrefix { .. }
        }
    );
}

#[test]
fn package_upstream_rejects_snake_case_strip_prefix_key() {
    // Manifest field names are kebab-case; the port-recipe spelling
    // `strip_prefix` is not accepted here.
    let err = parse_project_err(&UPSTREAM.replace("strip-prefix =", "strip_prefix ="));
    assert!(err.to_string().contains("unknown field"), "{err:?}");
}

#[test]
fn package_upstream_rejects_escaping_copy_paths() {
    for (needle, replacement, field) in [
        (
            "from = \"scripts/zconf.h.prebuilt\"",
            "from = \"../secret\"",
            "from",
        ),
        ("to = \"zconf.h\"", "to = \"/etc/zconf.h\"", "to"),
    ] {
        let err = parse_project_err(&UPSTREAM.replace(needle, replacement));
        assert_matches!(
            &err,
            ManifestError::Upstream {
                source: cabin_core::UpstreamError::UnsafeCopyPath { field: f, .. }
            } if *f == field,
            "{replacement}: {err:?}"
        );
    }
}

#[test]
fn package_upstream_rejects_unknown_fields() {
    let err = parse_project_err(
        &UPSTREAM.replace("format = \"tar.gz\"", "format = \"tar.gz\"\nmirror = \"x\""),
    );
    assert!(err.to_string().contains("unknown field"), "{err:?}");
}

#[test]
fn package_upstream_rejects_unknown_copy_fields() {
    let err = parse_project_err(
        &UPSTREAM.replace("to = \"zconf.h\"", "to = \"zconf.h\"\nmode = \"0644\""),
    );
    assert!(err.to_string().contains("unknown field"), "{err:?}");
}

#[test]
fn conditional_sources_attach_to_the_named_target() {
    let manifest = r#"
            [package]
            name = "thread"
            version = "0.1.0"
            c-standard = "c11"
            cxx-standard = "c++17"

            [target.util]
            type = "library"
            sources = ["src/util.c"]

            [target.thread]
            type = "library"
            sources = ["src/future.cc"]

            [target.'cfg(family = "windows")'.sources]
            thread = ["src/win32/thread.cc"]

            [target.'cfg(family = "unix")'.sources]
            thread = ["src/pthread/thread.cc"]
            util = ["src/lock.c", "src/unlock.c"]
        "#;
    let package = parse_project(manifest);
    let named = |name: &str| {
        package
            .targets
            .iter()
            .find(|t| t.name.as_str() == name)
            .unwrap()
    };
    let linux = cabin_core::TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let paths: Vec<_> = named("util")
        .sources_for(&linux)
        .map(|p| p.as_str())
        .collect();
    assert_eq!(paths, ["src/util.c", "src/lock.c", "src/unlock.c"]);

    let target = named("thread");
    assert_eq!(target.sources, vec![Utf8PathBuf::from("src/future.cc")]);
    let conditional: Vec<(String, Vec<Utf8PathBuf>)> = target
        .conditional_sources
        .iter()
        .map(|c| (c.condition.to_string(), c.sources.clone()))
        .collect();
    assert_eq!(
        conditional,
        [
            (
                r#"family = "windows""#.to_owned(),
                vec![Utf8PathBuf::from("src/win32/thread.cc")]
            ),
            (
                r#"family = "unix""#.to_owned(),
                vec![Utf8PathBuf::from("src/pthread/thread.cc")]
            ),
        ]
    );
}

#[test]
fn profile_condition_cannot_also_select_sources() {
    let err = parse_project_err(
        r#"
            [package]
            name = "lib"
            version = "0.1.0"
            c-standard = "c11"
            cxx-standard = "c++17"

            [target.lib]
            type = "library"
            sources = ["base.c"]

            [target.'cfg(cc = "gcc")'.profile]
            cflags = ["-O2"]

            [target.'cfg(any(os = "linux", not(cxx = "clang")))'.profile]
            cxxflags = ["-O2"]

            [target.'cfg(any(os = "linux", not(cxx = "clang")))'.sources]
            lib = ["other.cc"]

            [target.'cfg(feature = "late")'.dependencies]
            extra = "1"
        "#,
    );
    assert_matches!(
        err,
        ManifestError::ConditionalSourcesNotPlatformOnly {
            table: "sources",
            ..
        }
    );
}

#[test]
fn conditional_sources_need_a_compiled_target_and_a_platform_condition() {
    let base = r#"
            [package]
            name = "lib"
            version = "0.1.0"
            c-standard = "c11"

            [target.lib]
            type = "library"
            sources = ["lib.c"]

            [target.headers]
            type = "header-only"
            include-dirs = ["include"]
            interface-c-standard = "c11"
        "#;
    for name in ["missing", "Headers"] {
        let err = parse_project_err(&format!(
            r#"{base}
[target.'cfg(os = "linux")'.sources]
{name} = ["linux.c"]
"#
        ));
        assert_matches!(
            &err,
            ManifestError::ConditionalSourcesUnknownTarget { table, target, .. }
                if *table == "sources" && target == name
        );
    }
    let err = parse_project_err(&format!(
        r#"{base}
[target.'cfg(os = "linux")'.sources]
headers = ["linux.c"]
"#
    ));
    assert_matches!(
        &err,
        ManifestError::HeaderOnlyDeclaresSources { target } if target == "headers"
    );
    let err = parse_project_err(&format!(
        r#"{base}
[target.'cfg(feature = "simd")'.sources]
lib = ["simd.c"]
"#
    ));
    assert_matches!(err, ManifestError::ConditionalSourcesNotPlatformOnly { .. });
}

#[test]
fn conditional_interface_defines_attach_to_the_named_target() {
    let manifest = r#"
            [package]
            name = "asock"
            version = "0.1.0"

            [target.asock]
            type = "header-only"
            include-dirs = ["include"]
            interface-cxx-standard = "c++17"
            interface-defines = ["ASOCK_API"]

            [target.'cfg(os = "windows")'.interface-defines]
            asock = ["WIN32", "ASOCK_API=1"]

            [target.'cfg(family = "unix")'.interface-defines]
            asock = ["ASOCK_POSIX"]
        "#;
    let package = parse_project(manifest);
    let target = &package.targets[0];
    let conditional: Vec<(String, Vec<String>)> = target
        .conditional_interface_defines
        .iter()
        .map(|c| (c.condition.to_string(), c.defines.clone()))
        .collect();
    assert_eq!(
        conditional,
        [
            (
                r#"os = "windows""#.to_owned(),
                vec!["WIN32".to_owned(), "ASOCK_API=1".to_owned()]
            ),
            (
                r#"family = "unix""#.to_owned(),
                vec!["ASOCK_POSIX".to_owned()]
            ),
        ]
    );
}

#[test]
fn a_cfg_key_stands_at_its_own_header_or_where_it_is_first_named() {
    let order = |last: &str| {
        let package = parse_project(&format!(
            r#"
            [target.'cfg(family = "unix")'.dependencies]
            zlib = "1"

            [target.'cfg(os = "linux")'.interface-defines]
            lib = ["LEVEL=1"]

            [package]
            name = "lib"
            version = "0.1.0"

            [target.lib]
            type = "header-only"
            interface-c-standard = "c11"

            {last}
            "#
        ));
        let defines = &package.targets[0].conditional_interface_defines;
        let defines: Vec<_> = defines.iter().map(|it| it.defines[0].clone()).collect();
        defines
    };
    assert_eq!(
        order(
            r#"[target.'cfg(family = "unix")'.interface-defines]
            lib = ["LEVEL=2"]"#
        ),
        ["LEVEL=2", "LEVEL=1"]
    );
    assert_eq!(
        order(
            r#"[target.'cfg(family = "unix")']
            interface-defines.lib = ["LEVEL=2"]"#
        ),
        ["LEVEL=1", "LEVEL=2"]
    );
}

#[test]
fn conditional_interface_defines_need_a_library_a_valid_list_and_a_platform_condition() {
    let base = r#"
            [package]
            name = "lib"
            version = "0.1.0"
            c-standard = "c11"

            [target.lib]
            type = "library"
            sources = ["lib.c"]

            [target.app]
            type = "executable"
            sources = ["main.c"]
        "#;
    let parse = |table: &str| parse_project_err(&format!("{base}\n{table}\n"));
    for name in ["missing", "Lib"] {
        let err = parse(&format!(
            r#"[target.'cfg(os = "linux")'.interface-defines]
{name} = ["FOO"]"#
        ));
        assert_matches!(
            &err,
            ManifestError::ConditionalSourcesUnknownTarget { table, target, .. }
                if *table == "interface-defines" && target == name
        );
    }
    let err = parse(
        r#"[target.'cfg(os = "linux")'.interface-defines]
app = ["FOO"]"#,
    );
    assert_matches!(
        &err,
        ManifestError::InterfaceFieldOnNonLibrary { target, field, .. }
            if target == "app" && *field == "interface-defines"
    );
    for list in [r#"["-DFOO"]"#, r#"["FOO=1", "FOO=2"]"#] {
        let err = parse(&format!(
            r#"[target.'cfg(os = "linux")'.interface-defines]
lib = {list}"#
        ));
        assert_matches!(
            &err,
            ManifestError::InvalidInterfaceDefine { target, .. } if target == "lib",
            "{list}"
        );
    }
    for condition in [r#"feature = "simd""#, r#"cc = "gcc""#] {
        let err = parse(&format!(
            r#"[target.'cfg({condition})'.interface-defines]
lib = ["FOO"]"#
        ));
        assert_matches!(
            &err,
            ManifestError::ConditionalSourcesNotPlatformOnly { table, .. }
                if *table == "interface-defines",
            "{condition}"
        );
    }
}

#[test]
fn instruction_sets_key_plain_and_conditional_sources() {
    let base = r#"
            [package]
            name = "sum"
            version = "0.1.0"
            c-standard = "c11"

            [target.sum]
            type = "library"
            sources = ["src/sum.c"]

            [target.'cfg(any(arch = "x86", arch = "x86_64"))'.sources]
            sum = ["src/sum_sse41.c", "src/sum_avx2.c"]
        "#;
    let package = parse_project(&format!(
        r#"{base}
[target.sum.instruction-sets]
"src/sum_sse41.c" = ["sse4.1"]
"src/sum_avx2.c" = ["avx", "avx2", "fma", "f16c", "avx512f", "avx512cd", "avx512bw", "avx512dq", "avx512vl"]
"#
    ));
    assert_eq!(
        package.targets[0].instruction_sets,
        BTreeMap::from([
            (
                Utf8PathBuf::from("src/sum_avx2.c"),
                vec![
                    InstructionSet::Avx,
                    InstructionSet::Avx2,
                    InstructionSet::Fma,
                    InstructionSet::F16c,
                    InstructionSet::Avx512f,
                    InstructionSet::Avx512cd,
                    InstructionSet::Avx512bw,
                    InstructionSet::Avx512dq,
                    InstructionSet::Avx512vl,
                ]
            ),
            (
                Utf8PathBuf::from("src/sum_sse41.c"),
                vec![InstructionSet::Sse41]
            ),
        ])
    );

    let err = parse_project_err(&format!(
        r#"{base}
[target.sum.instruction-sets]
"src/other.c" = ["avx2"]
"#
    ));
    assert_matches!(
        &err,
        ManifestError::Validation(ValidationError::InstructionSetsForUnknownSource { path, .. })
            if path == "src/other.c"
    );
    let err = parse_project_err(&format!(
        r#"{base}
[target.sum.instruction-sets]
"src/sum.c" = ["avx512"]
"#
    ));
    assert!(err.to_string().contains("unknown variant"), "{err:?}");
}

#[test]
fn header_imports_name_cxx_sources_and_headers_inside_their_root() {
    let base = r#"
        [package]
        name = "units"
        version = "0.1.0"
        c-standard = "c11"
        cxx-standard = "c++20"
        [target.app]
        type = "executable"
        sources = ["main.cc", "helper.c", "api.cppm", "view.mm"]
        [target.'cfg(os = "linux")'.sources]
        app = ["linux.cc"]
        [target.app.header-units]
        "linux.cc" = ["local.hpp"]
        "local.hpp" = ["@out/nested/config.h", "@system/vector", "@systematic/tag"]
    "#;
    let package = parse_project(base);
    let files: Vec<_> = package.targets[0]
        .declared_inputs()
        .map(camino::Utf8Path::as_str)
        .collect();
    assert_eq!(
        files,
        [
            "main.cc",
            "helper.c",
            "api.cppm",
            "view.mm",
            "linux.cc",
            "local.hpp",
            "@systematic/tag"
        ]
    );
    for key in ["missing.cc", "helper.c", "view.mm", "unused.hpp"] {
        let err = parse_project_err(&format!(r#"{base}"{key}" = ["a.h"]"#));
        assert_matches!(
            err,
            ManifestError::Validation(ValidationError::UnknownHeaderUnitImporter { path, .. })
                if path == key
        );
    }
    assert_matches!(
        parse_project_err(&format!(r#"{base}"api.cppm" = ["a.h"]"#)),
        ManifestError::Validation(ValidationError::HeaderUnitsInModuleInterface { path, .. })
            if path == "api.cppm"
    );
    let prefixed = |exclude: &str| {
        let keys = format!("[target.app]\ncxx-pch = \"pch.h\"\npch-exclude = [{exclude}]");
        base.replace("[target.app]", &keys)
    };
    assert_matches!(
        parse_project_err(&prefixed("\"main.cc\"")),
        ManifestError::Validation(ValidationError::HeaderUnitsAfterPrecompiledHeader { path, .. })
            if path == "linux.cc"
    );
    parse_project(&prefixed("\"linux.cc\""));
    for header in [
        "",
        "/a.h",
        "../a.h",
        "C:/a.h",
        "@out/../a.h",
        "@out//a.h",
        "@system/",
        "@system/-",
        "@system/@args",
        "@system/../escape",
        "@system//abs",
    ] {
        let err = parse_project_err(&format!(r#"{base}"main.cc" = ["{header}"]"#));
        assert_matches!(
            err,
            ManifestError::Validation(ValidationError::InvalidHeaderUnitPath { path, .. })
                if path == header
        );
    }
}

#[test]
fn precompiled_header_keys_name_package_headers_and_declared_sources() {
    let base = r#"
            [package]
            name = "words"
            version = "0.1.0"
            c-standard = "c11"
            cxx-standard = "c++17"

            [target.words]
            type = "executable"
            sources = ["src/main.cc", "src/x.c"]

            [target.'cfg(os = "linux")'.sources]
            words = ["src/unix.cc"]
        "#;
    let manifest = |keys: &str| {
        base.replace(
            "sources = [\"src/main.cc\", \"src/x.c\"]",
            &format!("sources = [\"src/main.cc\", \"src/x.c\"]\n{keys}"),
        )
    };
    let package = parse_project(&manifest(
        r#"cxx-pch = "src/pch.h"
c-pch = "include/c_pch.h"
pch-exclude = ["src/x.c", "src/unix.cc"]"#,
    ));
    let pch = &package.targets[0].pch;
    assert_eq!(pch.cxx.as_deref(), Some(camino::Utf8Path::new("src/pch.h")));
    assert_eq!(
        pch.c.as_deref(),
        Some(camino::Utf8Path::new("include/c_pch.h"))
    );
    assert_eq!(
        pch.exclude,
        ["src/unix.cc", "src/x.c"].map(Utf8PathBuf::from).into()
    );

    for (keys, outside) in [
        (r#"cxx-pch = "/abs/pch.h""#, "/abs/pch.h"),
        (r#"c-pch = "../pch.h""#, "../pch.h"),
    ] {
        let err = parse_project_err(&manifest(keys));
        assert_matches!(
            &err,
            ManifestError::Validation(ValidationError::PchOutsidePackage { path, .. })
                if path == outside
        );
    }
    for unknown in ["src/other.cc", "src/*.cc", "src/pch.h"] {
        let err = parse_project_err(&manifest(&format!("pch-exclude = [\"{unknown}\"]")));
        assert_matches!(
            &err,
            ManifestError::Validation(ValidationError::PchExcludeOfUnknownSource { path, .. })
                if path == unknown
        );
    }

    let err = parse_project_err(
        r#"
            [package]
            name = "headers"
            version = "0.1.0"

            [target.headers]
            type = "header-only"
            include-dirs = ["include"]
            cxx-pch = "include/pch.h"
        "#,
    );
    assert_matches!(&err, ManifestError::HeaderOnlyDeclaresPch { target } if target == "headers");
}

#[test]
fn fp_contract_off_is_the_only_accepted_value() {
    for kind in [
        "library",
        "shared-library",
        "plugin",
        "executable",
        "test",
        "example",
    ] {
        let package = parse_project(&format!(
            r#"
                [package]
                name = "blas"
                version = "0.1.0"
                c-standard = "c11"

                [target.blas]
                type = "{kind}"
                sources = ["src/gemm.c"]
                fp-contract = "off"
            "#
        ));
        assert_eq!(
            package.targets[0].fp_contract,
            Some(cabin_core::FpContract::Off),
            "{kind}"
        );
    }

    let package = parse_project(
        r#"
            [package]
            name = "blas"
            version = "0.1.0"
            c-standard = "c11"

            [target.blas]
            type = "library"
            sources = ["src/gemm.c"]
        "#,
    );
    assert_eq!(package.targets[0].fp_contract, None);

    for value in [r#""on""#, r#""fast""#, r#""OFF""#, "false", "true"] {
        let err = parse_project_err(&format!(
            r#"
                [package]
                name = "blas"
                version = "0.1.0"
                c-standard = "c11"

                [target.blas]
                type = "library"
                sources = ["src/gemm.c"]
                fp-contract = {value}
            "#
        ));
        assert!(err.to_string().contains("`off`"), "{value}: {err}");
    }

    let err = parse_project_err(
        r#"
            [package]
            name = "headers"
            version = "0.1.0"

            [target.headers]
            type = "header-only"
            include-dirs = ["include"]
            fp-contract = "off"
        "#,
    );
    assert_matches!(
        &err,
        ManifestError::HeaderOnlyDeclaresFpContract { target } if target == "headers"
    );
}

/// The settings are a target's: no package, profile or conditional
/// table takes them.
#[test]
fn compile_settings_outside_a_target_are_unknown_fields() {
    for table in [
        "",
        "[profile.release]",
        "[target.'cfg(family = \"unix\")']",
        "[target.'cfg(family = \"unix\")'.profile]",
    ] {
        for (field, value) in [
            ("fp-contract", r#""off""#),
            ("float-store", "true"),
            ("strict-aliasing", "false"),
            ("wrapv", "true"),
            ("objc-arc", "true"),
        ] {
            let err = parse_project_err(&format!(
                r#"
                    [package]
                    name = "blas"
                    version = "0.1.0"
                    {table}
                    {field} = {value}
                "#
            ));
            let message = err.to_string();
            assert!(
                message.contains(&format!("unknown field `{field}`")),
                "{table}: {message}"
            );
        }
    }
}

/// A package whose one target, `view`, holds `lines`.
fn parse_view_target(lines: &str) -> Result<ParsedManifest, ManifestError> {
    parse_manifest_str(&format!(
        r#"
            [package]
            name = "view"
            version = "0.1.0"
            c-standard = "c11"

            [target.view]
            {lines}
        "#
    ))
}

#[test]
fn float_store_is_a_boolean_that_defaults_to_false() {
    let parse = |kind: &str, line: &str| {
        parse_view_target(&format!(
            "type = \"{kind}\"\nsources = [\"src/dd.c\"]\n{line}"
        ))
    };
    for kind in [
        "library",
        "shared-library",
        "plugin",
        "executable",
        "test",
        "example",
    ] {
        let package = parse(kind, "float-store = true").unwrap().package.unwrap();
        assert!(package.targets[0].float_store, "{kind}");
    }
    for line in ["", "float-store = false"] {
        let package = parse("library", line).unwrap().package.unwrap();
        assert!(!package.targets[0].float_store, "{line}");
    }
    for value in [r#""true""#, "1", r#""on""#] {
        let err = parse("library", &format!("float-store = {value}")).unwrap_err();
        assert!(err.to_string().contains("a boolean"), "{value}: {err}");
    }

    let header_only = |value: &str| {
        parse_manifest_str(&format!(
            r#"
                [package]
                name = "headers"
                version = "0.1.0"

                [target.headers]
                type = "header-only"
                include-dirs = ["include"]
                interface-c-standard = "c11"
                float-store = {value}
            "#
        ))
    };
    assert_matches!(
        &header_only("true").unwrap_err(),
        ManifestError::HeaderOnlyDeclaresFloatStore { target } if target == "headers"
    );
    // `false` is the absent field.
    header_only("false").unwrap();
}

#[test]
fn strict_aliasing_defaults_to_true_and_needs_sources() {
    for (value, strict) in [(None, true), (Some("true"), true), (Some("false"), false)] {
        let line = value.map(|value| format!("strict-aliasing = {value}"));
        let line = line.unwrap_or_default();
        let library = format!("type = \"library\"\nsources = [\"view.c\"]\n{line}");
        let package = parse_view_target(&library).unwrap().package.unwrap();
        assert_eq!(package.targets[0].strict_aliasing, strict, "{line}");
        let headers = format!("type = \"header-only\"\ninterface-c-standard = \"c11\"\n{line}");
        let parsed = parse_view_target(&headers);
        if strict {
            parsed.unwrap();
        } else {
            assert_matches!(
                parsed.unwrap_err(),
                ManifestError::HeaderOnlyDeclaresStrictAliasing { target } if target == "view"
            );
        }
    }
}

#[test]
fn wrapv_defaults_to_false_and_needs_sources() {
    for (line, wrapv) in [
        ("", false),
        ("wrapv = false", false),
        ("wrapv = true", true),
    ] {
        let library = format!("type = \"library\"\nsources = [\"view.c\"]\n{line}");
        let package = parse_view_target(&library).unwrap().package.unwrap();
        assert_eq!(package.targets[0].wrapv, wrapv, "{line}");
    }
    assert_matches!(
        parse_view_target("type = \"header-only\"\ninterface-c-standard = \"c11\"\nwrapv = true").unwrap_err(),
        ManifestError::HeaderOnlyDeclaresWrapv { target } if target == "view"
    );
}

#[test]
fn objc_arc_defaults_to_false_and_needs_sources() {
    for (line, arc) in [
        ("", false),
        ("objc-arc = false", false),
        ("objc-arc = true", true),
    ] {
        let library = format!("type = \"library\"\nsources = [\"view.m\"]\n{line}");
        let package = parse_view_target(&library).unwrap().package.unwrap();
        assert_eq!(package.targets[0].objc_arc, arc, "{line}");
    }
    assert_matches!(
        parse_view_target("type = \"header-only\"\ninterface-c-standard = \"c11\"\nobjc-arc = true").unwrap_err(),
        ManifestError::HeaderOnlyDeclaresObjcArc { target } if target == "view"
    );
}

fn manifest_with_license(license: &str) -> String {
    format!(
        r#"
        [package]
        name = "demo"
        version = "1.0.0"
        license = "{license}"
    "#
    )
}

#[test]
fn package_license_is_validated_and_kept_verbatim() {
    let license = "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)";
    let package = parse_project(&manifest_with_license(license));
    assert_eq!(
        package
            .license
            .as_ref()
            .map(cabin_core::LicenseExpression::as_str),
        Some(license)
    );
}

/// An omitted `license` is unspecified: no default is invented.
#[test]
fn package_without_license_is_unspecified() {
    assert_eq!(parse_project(MINIMAL).license, None);
}

#[test]
fn package_display_rejects_invalid_declarations() {
    for (field, value) in [
        ("description", r#""　 ""#),
        ("description", r#""a\nb""#),
        ("description", r#""a\u2028b""#),
        ("description", r#""a\u202eb""#),
        ("repository", r#""../local""#),
        ("homepage", r#""http://example.org""#),
        ("documentation", r#""https://private-user@example.org/doc""#),
        ("repository", r#""https://@example.org/""#),
        ("homepage", r#""mailto:private-user@example.org""#),
        ("repository", r#""https:example.org""#),
        ("homepage", r#""https://example.org/a b""#),
        ("documentation", r#""https://example.org/a\u00a0b""#),
        ("homepage", r#""https://example.org/%xz""#),
        ("readme", r#""../README.md""#),
        ("readme", r#""C:\\README.md""#),
        ("license-file", r#""/LICENSE""#),
        ("license-file", r#""legal/../LICENSE""#),
        ("license-file", "{ workspace = true }"),
        ("readme", "true"),
        ("descriptions", r#""Misspelled""#),
        ("keywords", r#"[""]"#),
        ("keywords", r#"["-dash"]"#),
        ("keywords", r#"["naïve"]"#),
        ("keywords", r#"["123456789012345678901"]"#),
        ("keywords", r#"["a","b","c","d","e","f"]"#),
    ] {
        let error = parse_project_err(&format!("{MINIMAL}{field} = {value}")).to_string();
        assert!(error.contains(field), "{field} = {value}: {error}");
        assert!(!error.contains("private-user"), "{error}");
    }
}

#[test]
fn package_description_limit_counts_utf8_bytes() {
    let manifest = |s: &str| format!(r#"{MINIMAL}description = "{s}""#);
    parse_project(&manifest(&"é".repeat(256)));
    parse_project_err(&manifest(&"é".repeat(257)));
}

#[test]
fn package_display_bounds_normalized_urls() {
    let prefix = "https://example.org/@project/";
    let link = format!("{prefix}{}", "x".repeat(2048 - prefix.len()));
    let manifest = |link: &str| format!(r#"{MINIMAL}homepage = "{link}""#);
    let package = parse_project(&manifest(&link));
    assert_eq!(package.display.homepage.as_deref(), Some(link.as_str()));
    let expanding = format!("{}é", &link[..2046]);
    parse_project_err(&manifest(&expanding));
}

#[test]
fn package_license_rejects_an_invalid_expression() {
    let err = parse_project_err(&manifest_with_license("MIT OR Apache2"));
    assert_matches!(err, ManifestError::License { .. });
    let rendered = err.to_string();
    assert!(
        rendered.starts_with(
            r#"invalid `[package] license`: "MIT OR Apache2" is not a valid SPDX license expression: "#
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("https://spdx.org/licenses/"),
        "{rendered}"
    );
}

#[test]
fn conditional_lists_reach_named_targets_in_row_order() {
    let manifest = |extra: &str| {
        format!(
            r#"
            [package]
            name = "demo"
            version = "0.1.0"
            c-standard = "c11"

            [target.a]
            type = "library"

            [target.b]
            type = "library"

            [target.'cfg(os = "linux")'.sources]
            b = ["b-linux.c"]
            a = ["a-linux.c"]

            [target.'cfg(os = "linux")'.interface-defines]
            b = ["B_LINUX"]

            [target.'cfg(os = "macos")'.sources]
            b = ["b-macos.c"]
            {extra}
            "#
        )
    };
    let package = parse_project(&manifest(""));
    let sources: Vec<Vec<&str>> = package
        .targets
        .iter()
        .map(|target| {
            target
                .conditional_sources
                .iter()
                .flat_map(|row| row.sources.iter().map(|source| source.as_str()))
                .collect()
        })
        .collect();
    assert_eq!(sources, [vec!["a-linux.c"], vec!["b-linux.c", "b-macos.c"]]);
    assert!(package.targets[0].conditional_interface_defines.is_empty());
    assert_eq!(
        package.targets[1].conditional_interface_defines[0].defines,
        ["B_LINUX"]
    );
    assert_matches!(
        parse_project_err(&manifest("n = []\n            m = []")),
        ManifestError::ConditionalSourcesUnknownTarget { condition, target, .. }
            if condition.contains(r#"os = "macos""#) && target == "m"
    );
}
