//! The dependency walk both index sources share: the file loader
//! reads each package document from disk by name, and
//! `cabin-index-http` fetches it.

use std::collections::{BTreeMap, BTreeSet};

use cabin_core::PackageName;
use vstd::prelude::*;

use crate::model::IndexEntry;

verus! {

/// Whether an unreadable package is left out instead of failing the
/// walk.  In a `saved` index the document of one that only some version
/// depends on may be missing: the version came out after the run that
/// saved the index, or was not selected then.  Resolution asks for what
/// it needs, and one it `asked` for fails.
fn leaves_out_unreadable(saved: bool, asked: bool) -> (leaves_out: bool)
    ensures
        leaves_out == (saved && !asked),
{
    saved && !asked
}

} // verus!

/// Load the packages reachable from `roots` through non-optional
/// dependency edges, never asking for a name in `known` or one that is
/// loaded already.
///
/// The walk goes in waves: `fetch` gets every name the previous wave
/// newly reached, in sorted order, and returns their entries in that
/// order, so a caller can fetch a wave concurrently.  Every non-yanked
/// version's edges are followed, because resolution may select any of
/// them; a yanked version is selected only when the lockfile pins it,
/// and resolution then requests its dependencies.
/// Optional edges are left for resolution to request once a feature
/// enables one.  `fetch` returns `None` for a package the index does
/// not have, which is recorded as an entry without versions: whether a
/// missing package matters is the resolver's call, since an unselected
/// version's dependency must not fail the walk.
///
/// `saved` is for an index read without the network.  A package below
/// `roots` that `fetch` fails for is then left out of the result, and
/// asked for again by a later wave that reaches it.
///
/// # Errors
/// Returns the first error `fetch` returns, with `saved` only for `roots`.
pub fn walk_dependencies<E>(
    roots: &[PackageName],
    known: &BTreeSet<PackageName>,
    saved: bool,
    mut fetch: impl FnMut(&[PackageName]) -> Result<Vec<Option<IndexEntry>>, E>,
) -> Result<BTreeMap<PackageName, IndexEntry>, E> {
    let mut packages: BTreeMap<PackageName, IndexEntry> = BTreeMap::new();
    let mut wave: BTreeSet<PackageName> = roots.iter().cloned().collect();
    let mut asked = true;
    loop {
        wave.retain(|name| !packages.contains_key(name) && !known.contains(name));
        if wave.is_empty() {
            return Ok(packages);
        }
        let mut names: Vec<PackageName> = std::mem::take(&mut wave).into_iter().collect();
        let entries = if leaves_out_unreadable(saved, asked) {
            let mut entries = Vec::new();
            names.retain(|name| {
                let fetched = fetch(std::slice::from_ref(name));
                fetched.map(|entry| entries.extend(entry)).is_ok()
            });
            entries
        } else {
            fetch(&names)?
        };
        asked = false;
        for (name, entry) in names.into_iter().zip(entries) {
            let entry = entry.unwrap_or_else(|| IndexEntry {
                name: name.clone(),
                versions: BTreeMap::new(),
                unreadable: BTreeMap::new(),
                document: None,
            });
            for meta in entry.versions.values().filter(|meta| !meta.yanked) {
                wave.extend(
                    meta.resolved_dependencies(|_, edge| !edge.optional)
                        .into_keys()
                        .cloned(),
                );
            }
            packages.insert(name, entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceContext, parse_package_entry};
    use std::path::Path;

    /// It asks for no name that is known, that only an optional edge or a
    /// yanked version needs, or that it asked for before.
    #[test]
    fn the_walk_batches_build_and_normal_edges_and_asks_once_even_on_cycles() {
        let name = |s: &str| PackageName::new(s).unwrap();
        let parse = |text| {
            parse_package_entry(text, None, &SourceContext::LocalDir(Path::new(".")), None).unwrap()
        };
        let app = parse(
            r#"{
            "schema": 1, "name": "app", "versions": {
                "0.9.0": { "license": "MIT", "yanked": true, "dependencies": { "gone": "^1" } },
                "1.0.0": { "license": "MIT", "build-dependencies": { "tool": "^1" } },
                "2.0.0": { "license": "MIT", "dependencies": {
                    "known": "^1", "lib": "^1",
                    "optional": { "version": "^1", "optional": true }
                } },
                "3.0.0": { "license": "MIT", "yanked": true, "dependencies": { "gone": "^1" } }
            }
        }"#,
        );
        let tool = parse(
            r#"{
            "schema": 1, "name": "tool", "versions": {
                "1.0.0": { "license": "MIT", "dependencies": { "app": "^1", "lib": "^1" } }
            }
        }"#,
        );
        let roots = ["other", "app", "known", "app"].map(name);
        let known = BTreeSet::from([name("known")]);
        let mut waves = [
            (["app", "other"], vec![Some(app.clone()), None]),
            (["lib", "tool"], vec![None, Some(tool.clone())]),
        ]
        .into_iter();
        let loaded = walk_dependencies(&roots, &known, false, |names| {
            let (expected, entries) = waves.next().expect("no repeated lookups");
            assert_eq!(names, expected.map(name));
            Ok::<_, ()>(entries)
        })
        .unwrap();
        assert!(loaded.keys().eq(&["app", "lib", "other", "tool"].map(name)));
        assert_eq!(loaded[&name("app")], app);
        assert_eq!(loaded[&name("tool")], tool);
        for absent in ["lib", "other"] {
            let entry = &loaded[&name(absent)];
            assert_eq!(entry.name.as_str(), absent);
            assert!(entry.versions.is_empty());
        }
    }

    /// Any other index fails there, and asks for nothing more.
    #[test]
    fn a_saved_index_leaves_out_what_it_cannot_read_unless_asked_for_it() {
        let name = |s: &str| PackageName::new(s).unwrap();
        let entry = |text: &str| {
            let place = SourceContext::LocalDir(Path::new("."));
            parse_package_entry(text, None, &place, None).unwrap()
        };
        let app = entry(
            r#"{
            "schema": 1, "name": "app", "versions": {
                "1.0.0": { "license": "MIT", "dependencies": { "tool": "^1" } },
                "2.0.0": { "license": "MIT", "dependencies": { "lib": "^1" } }
            }
        }"#,
        );
        let tool = entry(
            r#"{
            "schema": 1, "name": "tool", "versions": {
                "1.0.0": { "license": "MIT", "dependencies": { "next": "^1" } }
            }
        }"#,
        );
        let walk = |root: &str, saved| {
            let mut asked = Vec::new();
            let walked = walk_dependencies(&[name(root)], &BTreeSet::new(), saved, |names| {
                asked.extend(names.iter().map(ToString::to_string));
                let entry = |name: &PackageName| match name.as_str() {
                    "app" => Ok(Some(app.clone())),
                    "tool" => Ok(Some(tool.clone())),
                    "next" => Ok(None),
                    missing => Err(missing.to_owned()),
                };
                names.iter().map(entry).collect()
            });
            let found = walked.map(|packages| packages.into_keys().collect::<Vec<_>>());
            (found, asked.join(" "))
        };
        let lib = || Err("lib".to_owned());
        assert_eq!(
            walk("app", true),
            (
                Ok(["app", "next", "tool"].map(name).to_vec()),
                "app lib tool next".to_owned()
            )
        );
        assert_eq!(walk("app", false), (lib(), "app lib tool".to_owned()));
        assert_eq!(walk("lib", true), (lib(), "lib".to_owned()));
    }
}
