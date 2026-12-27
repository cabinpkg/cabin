//! The dependency walk both index sources share: the file loader
//! reads each package document from disk by name, and
//! `cabin-index-http` fetches it.

use std::collections::{BTreeMap, BTreeSet};

use cabin_core::PackageName;

use crate::model::IndexEntry;

/// Load the packages reachable from `roots` through non-optional
/// dependency edges, never asking for a name in `known` or one asked
/// for before.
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
/// # Errors
/// Returns the first error `fetch` returns.
pub fn walk_dependencies<E>(
    roots: &[PackageName],
    known: &BTreeSet<PackageName>,
    mut fetch: impl FnMut(&[PackageName]) -> Result<Vec<Option<IndexEntry>>, E>,
) -> Result<BTreeMap<PackageName, IndexEntry>, E> {
    let mut packages: BTreeMap<PackageName, IndexEntry> = BTreeMap::new();
    let mut wave: BTreeSet<PackageName> = roots.iter().cloned().collect();
    loop {
        wave.retain(|name| !packages.contains_key(name) && !known.contains(name));
        if wave.is_empty() {
            return Ok(packages);
        }
        let names: Vec<PackageName> = std::mem::take(&mut wave).into_iter().collect();
        let entries = fetch(&names)?;
        for (name, entry) in names.into_iter().zip(entries) {
            let entry = entry.unwrap_or_else(|| IndexEntry {
                name: name.clone(),
                versions: BTreeMap::new(),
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

    #[test]
    fn the_walk_batches_build_and_normal_edges_and_asks_once_even_on_cycles() {
        let name = |s: &str| PackageName::new(s).unwrap();
        let parse = |text| {
            parse_package_entry(text, None, &SourceContext::LocalDir(Path::new(".")), None).unwrap()
        };
        let app = parse(
            r#"{
            "schema": 1, "name": "app", "versions": {
                "1.0.0": { "license": "MIT", "build-dependencies": { "tool": "^1" } },
                "2.0.0": { "license": "MIT", "dependencies": { "lib": "^1" } }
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
        let roots = [name("other"), name("app"), name("app")];
        let mut waves = [
            (["app", "other"], vec![Some(app.clone()), None]),
            (["lib", "tool"], vec![None, Some(tool.clone())]),
        ]
        .into_iter();
        let loaded = walk_dependencies(&roots, &BTreeSet::new(), |names| {
            let (expected, entries) = waves.next().expect("no repeated lookups");
            assert_eq!(names, expected.map(name));
            Ok::<_, ()>(entries)
        })
        .unwrap();
        assert_eq!(loaded[&name("app")], app);
        assert_eq!(loaded[&name("tool")], tool);
        for absent in ["lib", "other"] {
            let entry = &loaded[&name(absent)];
            assert_eq!(entry.name.as_str(), absent);
            assert!(entry.versions.is_empty());
        }
    }
}
