use std::path::Path;

use cabin_build::BuildGraph;
use cabin_driver::path_str;
#[cfg(verus_only)]
use cabin_driver::path_text;
use serde::Serialize;
use vstd::prelude::*;

use crate::error::NinjaError;
use crate::writer::Changed;

/// Write a Clang JSON Compilation Database of the
/// [`BuildGraph::compile_commands`] of `graph` to `path`, and return
/// whether the file changed.
///
/// Each entry spells its command as an `arguments` array, which Clang
/// reads verbatim on every host; a `command` string would need the
/// quoting of the host Clang tooling runs on (Windows command-line
/// rules on Windows, Bash rules elsewhere).
///
/// The file is written only when its contents change or it is a link, and
/// then atomically: the rendered JSON lands in a sibling temporary file and
/// only renames onto `path` after a successful write, so an interrupted
/// run leaves the previous `compile_commands.json` in place.  The parent
/// directory must already exist.
///
/// GNU commands can read the empty header that [`crate::write_build_ninja`]
/// puts into the profile directory; without one, call
/// [`crate::write_empty_header`].
///
/// # Errors
/// Propagates [`NinjaError::Json`] from [`render_compile_commands`], and
/// returns [`NinjaError::Io`] when the atomic write to `path` fails (for
/// example, when the parent directory is missing).
#[tracing::instrument(level = "info", skip_all)]
pub fn write_compile_commands(path: &Path, graph: &BuildGraph) -> Result<bool, NinjaError> {
    let body = render_compile_commands(graph)?;
    let mut changed = Changed::default();
    let differs = changed.add(path, body);
    changed.write()?;
    Ok(differs)
}

/// Render the compilation database as a UTF-8 JSON string.  Pulled out so
/// unit tests can assert on the body without touching the filesystem.
///
/// The directory, file, and output paths come from the semantic build
/// graph as `Utf8Path`s, so emitting them as JSON strings is
/// infallible.
///
/// # Errors
/// Returns [`NinjaError::Json`] if `serde_json` fails to serialize the
/// entries.
#[tracing::instrument(level = "debug", skip_all)]
pub fn render_compile_commands(graph: &BuildGraph) -> Result<String, NinjaError> {
    Ok(serde_json::to_string_pretty(&entries(graph))?)
}

#[derive(Serialize)]
#[serde(remote = "Entry")]
#[verus_verify]
struct Entry<'a> {
    directory: &'a str,
    file: &'a str,
    arguments: &'a [String],
    output: &'a str,
}

impl Serialize for Entry<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

verus! {

spec fn represents(entry: Entry, command: cabin_build::CompileCommand) -> bool {
    &&& entry.directory@ == path_text(command.directory)
    &&& entry.file@ == path_text(command.file)
    &&& entry.arguments@ == command.arguments@
    &&& entry.output@ == path_text(command.output)
}

/// Preserve every invocation in order, including distinct outputs for
/// the same source. Serde serializes these fields and the argument array.
fn entries(graph: &BuildGraph) -> (out: Vec<Entry<'_>>)
    ensures
        out.len() == graph.compile_commands.len(),
        forall|i: int| 0 <= i < out.len() ==>
            represents(#[trigger] out@[i], graph.compile_commands@[i]),
{
    let mut entries: Vec<Entry<'_>> = Vec::with_capacity(graph.compile_commands.len());
    for cc in iter: &graph.compile_commands
        invariant
            entries.len() == iter.index(),
            forall|i: int| 0 <= i < entries.len() ==>
                represents(#[trigger] entries@[i], graph.compile_commands@[i]),
    {
        entries.push(Entry {
            directory: path_str(&cc.directory),
            file: path_str(&cc.file),
            arguments: &cc.arguments,
            output: path_str(&cc.output),
        });
    }
    entries
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_build::{BuildGraph, CompileCommand, Dialect};
    use camino::Utf8PathBuf;
    use std::collections::BTreeSet;

    fn graph_with_single_compile() -> BuildGraph {
        BuildGraph {
            actions: Vec::new(),
            dialect: Dialect::GnuLike,
            default_outputs: Vec::new(),
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
            compile_commands: vec![CompileCommand {
                directory: Utf8PathBuf::from("/abs/build"),
                file: Utf8PathBuf::from("/abs/src/main.cc"),
                arguments: vec![
                    "/usr/bin/g++".into(),
                    "-std=c++17".into(),
                    r#"-DMSG="a \b""#.into(),
                    "-c".into(),
                    "/abs/src/main.cc".into(),
                    "-o".into(),
                    "/abs/build/main.o".into(),
                ],
                output: Utf8PathBuf::from("/abs/build/main.o"),
            }],
        }
    }

    #[test]
    fn produces_valid_json_array() {
        let body = render_compile_commands(&graph_with_single_compile()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).expect("must be valid JSON");
        let arr = value.as_array().expect("top level must be an array");
        assert_eq!(arr.len(), 1);
    }

    #[test]
    fn keeps_multiple_commands_for_a_source_in_graph_order() {
        let mut graph = graph_with_single_compile();
        for output in ["one.o", "two.o"] {
            graph.compile_commands.push(CompileCommand {
                directory: "build".into(),
                file: "helper file.c".into(),
                arguments: ["cc", "-I.", "-I.", "-c", "helper file.c", "-o", output]
                    .map(String::from)
                    .into(),
                output: output.into(),
            });
        }
        let body = render_compile_commands(&graph).unwrap();
        let entries: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
        assert_eq!(entries.len(), graph.compile_commands.len());
        for (entry, command) in entries.iter().zip(&graph.compile_commands) {
            assert_eq!(entry["directory"], command.directory.as_str());
            assert_eq!(entry["file"], command.file.as_str());
            assert_eq!(entry["arguments"], serde_json::json!(command.arguments));
            assert_eq!(entry["output"], command.output.as_str());
        }
    }

    #[test]
    fn entry_has_required_fields() {
        let body = render_compile_commands(&graph_with_single_compile()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let entry = &value[0];
        assert_eq!(entry["directory"], "/abs/build");
        assert_eq!(entry["file"], "/abs/src/main.cc");
        assert_eq!(entry["output"], "/abs/build/main.o");
        assert_eq!(
            entry["arguments"],
            serde_json::json!([
                "/usr/bin/g++",
                "-std=c++17",
                r#"-DMSG="a \b""#,
                "-c",
                "/abs/src/main.cc",
                "-o",
                "/abs/build/main.o",
            ])
        );
        assert!(entry.get("command").is_none());
    }

    #[test]
    fn empty_graph_renders_empty_array() {
        let graph = BuildGraph {
            actions: Vec::new(),
            dialect: Dialect::GnuLike,
            default_outputs: Vec::new(),
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            compile_commands: Vec::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
            planned_packages: BTreeSet::default(),
            build_context_packages: BTreeSet::default(),
        };
        let body = render_compile_commands(&graph).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(value.as_array().unwrap().is_empty());
    }

    #[test]
    fn write_compile_commands_creates_file_with_rendered_body() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("compile_commands.json");
        let graph = graph_with_single_compile();
        write_compile_commands(&path, &graph).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, render_compile_commands(&graph).unwrap());
    }

    #[test]
    fn write_compile_commands_replaces_existing_contents() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("compile_commands.json");
        std::fs::write(&path, "stale\n").unwrap();
        let graph = graph_with_single_compile();
        write_compile_commands(&path, &graph).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, render_compile_commands(&graph).unwrap());
    }

    #[test]
    fn write_compile_commands_reports_destination_when_parent_directory_missing() {
        let dir = assert_fs::TempDir::new().unwrap();
        let missing_parent = dir.path().join("nonexistent").join("compile_commands.json");
        let graph = graph_with_single_compile();
        let err = write_compile_commands(&missing_parent, &graph).unwrap_err();
        match err {
            NinjaError::Io { path, .. } => assert_eq!(path, missing_parent),
            other => panic!("expected NinjaError::Io, got {other:?}"),
        }
    }
}
