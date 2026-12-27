//! Package search, `GET /api/v1/packages?q=<text>&limit=<n>`
//! (`docs/remote-registry.md`, "Search"), over the catalog the publish
//! pass stored in INDEX (`documents::catalog_json`).
//!
//! The catalog lists the packages with a served, non-yanked version and
//! nothing else, so every package here is one a reader may see.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};

use crate::{documents, routes, user_api};

/// How many packages an answer names when the request does not say.
pub const DEFAULT_LIMIT: usize = 10;

/// The most packages one answer names.
pub const MAX_LIMIT: usize = 100;

pub const INVALID_LIMIT: &str = "the limit query parameter must be a number from 1 to 100";

/// The detail of a search's 503 when there is no good catalog to answer
/// from, which is not an answer that nothing matches.
pub const CATALOG_UNAVAILABLE: &str =
    "search is unavailable: the registry has no usable package catalog right now";

/// The largest catalog search reads. Every request that finds no copy
/// in its instance holds the whole document, in the memory all requests
/// of the instance share. Parsing 9 MiB took 12 MiB of `WebAssembly`
/// memory and 35 ms under V8, the half MiB of 1,200 packages 1 MiB and
/// 8 ms.
pub const MAX_CATALOG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Query {
    text: String,
    limit: usize,
}

/// Validates the query parameters: the text under the rules of the
/// dashboard's search ([`user_api::parse_search_query`]), the limit from
/// 1 to [`MAX_LIMIT`].
///
/// # Errors
///
/// A fixed string that never echoes request bytes.
pub fn parse_query(q: Option<&str>, limit: Option<&str>) -> Result<Query, &'static str> {
    let text = user_api::parse_search_query(q)?;
    let limit = match limit {
        None => DEFAULT_LIMIT,
        Some(limit) => limit
            .parse()
            .ok()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .ok_or(INVALID_LIMIT)?,
    };
    Ok(Query { text, limit })
}

/// What search keeps of one catalog package.
#[derive(Debug, PartialEq, Eq)]
pub struct Package {
    name: String,
    version: String,
    description: Option<String>,
}

// Serde also decodes structs from positional arrays. Require JSON objects
// at each level without buffering the fields search does not use.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a catalog object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
struct Catalog {
    schema: u32,
    packages: Vec<Object<CatalogPackage>>,
}

#[derive(Deserialize)]
struct CatalogPackage {
    name: String,
    latest: String,
    versions: Vec<Object<CatalogVersion>>,
}

#[derive(Deserialize)]
struct CatalogVersion {
    version: semver::Version,
    revision: String,
    #[serde(default, deserialize_with = "description")]
    description: Option<String>,
}

// Omission is valid. The website rejects an explicit null.
fn description<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

/// The packages of a stored catalog, in its order: by name. Each has
/// its `latest` version and that version's description.
///
/// # Errors
///
/// When the schema, identities, order or latest selection are invalid.
/// The caller keeps its last good catalog on error.
pub fn packages(catalog: &[u8]) -> Result<Vec<Package>, String> {
    // Serde can skip a string in an ignored field without checking its UTF-8.
    let text = str::from_utf8(catalog).map_err(|err| err.to_string())?;
    let Object(catalog): Object<Catalog> =
        serde_json::from_str(text).map_err(|err| err.to_string())?;
    if catalog.schema != 1 {
        return Err("unsupported catalog schema".to_owned());
    }
    if !catalog.packages.is_sorted_by(|a, b| a.0.name < b.0.name) {
        return Err("catalog packages are not in strict name order".to_owned());
    }
    let mut packages = Vec::with_capacity(catalog.packages.len());
    for Object(package) in catalog.packages {
        if !package.name.split_once('/').is_some_and(|(scope, name)| {
            routes::is_valid_scope(scope)
                && routes::is_valid_name(name)
                && !crate::names::is_device_stem(scope)
                && !crate::names::is_device_stem(name)
        }) {
            return Err("invalid catalog package name".to_owned());
        }
        let versions = package.versions;
        if versions.is_empty()
            || !versions.is_sorted_by(|a, b| a.0.version > b.0.version)
            || versions.iter().any(|Object(v)| {
                !v.version.build.is_empty() || !routes::is_valid_revision(&v.revision)
            })
        {
            return Err("invalid or unordered catalog versions".to_owned());
        }
        let index = documents::latest_index(versions.iter().map(|Object(v)| &v.version));
        let Object(latest) = versions
            .into_iter()
            .nth(index)
            .ok_or("no catalog version")?;
        if latest.version.to_string() != package.latest {
            return Err("incorrect latest catalog version".to_owned());
        }
        packages.push(Package {
            name: package.name,
            version: package.latest,
            description: latest.description,
        });
    }
    Ok(packages)
}

/// Where a package belongs in the answer to `text`: its name is the
/// text, starts with it, or it is found elsewhere in the name or the
/// description. A name counts with and without its scope.
fn rank(package: &Package, text: &str) -> Option<u8> {
    let full = package.name.as_str();
    let names = [full, full.split_once('/').map_or(full, |(_, name)| name)];
    if names.contains(&text) {
        Some(0)
    } else if names.iter().any(|name| name.starts_with(text)) {
        Some(1)
    } else if full.contains(text)
        || package
            .description
            .as_ref()
            .is_some_and(|description| description.to_ascii_lowercase().contains(text))
    {
        Some(2)
    } else {
        None
    }
}

/// The answer to `query` over `packages`, which are in name order.
pub fn search_json(packages: &[Package], query: &Query) -> String {
    let mut hits: Vec<(u8, &Package)> = packages
        .iter()
        .filter_map(|package| Some((rank(package, &query.text)?, package)))
        .collect();
    // Stable, so each rank stays in name order.
    hits.sort_by_key(|(rank, _)| *rank);
    let total = hits.len();
    let packages: Vec<serde_json::Value> = hits
        .into_iter()
        .take(query.limit)
        .map(|(_, package)| {
            let mut hit = serde_json::json!({
                "name": package.name,
                "version": package.version,
            });
            if let Some(description) = &package.description {
                hit["description"] = description.as_str().into();
            }
            hit
        })
        .collect();
    serde_json::json!({ "schema": 1, "total": total, "packages": packages }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{CatalogRow, catalog_json};

    /// The packages of the catalog the publish pass would store for
    /// `(scope, name, version, description)` rows.
    fn stored(rows: &[(&str, &str, &str, Option<&str>)]) -> Vec<Package> {
        let rows: Vec<CatalogRow> = rows
            .iter()
            .map(|(scope, name, version, description)| {
                let mut metadata = serde_json::json!({ "dependencies": { "zlib/zlib": "^1" } });
                if let Some(description) = description {
                    metadata["description"] = (*description).into();
                }
                CatalogRow {
                    scope: (*scope).to_owned(),
                    name: (*name).to_owned(),
                    version: (*version).to_owned(),
                    revision: "0123456789abcdef".to_owned(),
                    metadata_json: metadata.to_string(),
                }
            })
            .collect();
        packages(catalog_json(&rows).unwrap().as_bytes()).unwrap()
    }

    fn names(packages: &[Package], text: &str) -> Vec<String> {
        let query = parse_query(Some(text), Some("100")).unwrap();
        let answer: serde_json::Value =
            serde_json::from_str(&search_json(packages, &query)).unwrap();
        let names: Vec<String> = answer["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(answer["total"], names.len());
        names
    }

    #[test]
    fn exact_names_come_first_then_prefixes_then_the_rest_each_by_name() {
        let packages = stored(&[
            ("zeta", "fmt", "1.0.0", None),
            ("acme", "log", "1.0.0", Some("Logging built on FMT")),
            ("fmtlib", "scn", "1.0.0", None),
            ("acme", "libfmt", "1.0.0", None),
            ("acme", "fmt-extra", "1.0.0", None),
            ("fmtlib", "fmt", "1.0.0", None),
            ("acme", "zstd", "1.0.0", Some("Compression")),
        ]);
        assert_eq!(
            names(&packages, "fmt"),
            [
                "fmtlib/fmt",
                "zeta/fmt",
                "acme/fmt-extra",
                "fmtlib/scn",
                "acme/libfmt",
                "acme/log",
            ]
        );
        let query = parse_query(Some("fmt"), Some("1")).unwrap();
        let answer: serde_json::Value =
            serde_json::from_str(&search_json(&packages, &query)).unwrap();
        assert_eq!(answer["total"], 6);
        assert_eq!(answer["packages"].as_array().unwrap().len(), 1);
        assert_eq!(answer["packages"][0]["name"], "fmtlib/fmt");

        assert_eq!(names(&packages, " FmtLib/FMT "), ["fmtlib/fmt"]);
        // A dependency's name is in the catalog, but is not searched.
        assert!(names(&packages, "zlib").is_empty());
    }

    #[test]
    fn an_answer_names_the_latest_version_and_its_description() {
        let packages = stored(&[
            ("acme", "a", "1.0.0", Some("Old words")),
            ("acme", "a", "1.2.0", Some("Größen \"quoted\"")),
            ("acme", "a", "2.0.0-rc.1", Some("Next words")),
            ("acme", "b", "0.1.0", None),
        ]);
        let query = parse_query(Some("acme/"), None).unwrap();
        assert_eq!(
            search_json(&packages, &query),
            concat!(
                r#"{"schema":1,"total":2,"packages":["#,
                r#"{"name":"acme/a","version":"1.2.0","description":"Größen \"quoted\""},"#,
                r#"{"name":"acme/b","version":"0.1.0"}]}"#
            )
        );
        for other in ["old", "next"] {
            assert!(names(&packages, other).is_empty(), "{other}");
        }
    }

    #[test]
    fn an_empty_catalog_is_distinct_from_an_invalid_one() {
        assert!(stored(&[]).is_empty());
        assert!(
            packages(br#"  {"schema":1,"packages":[]}"#)
                .unwrap()
                .is_empty()
        );
        for bad in [
            "",
            "{}",
            "[]",
            "[1,[]]",
            r#"{"packages":[]}"#,
            r#"{"schema":2,"packages":[]}"#,
            r#"{"schema":1,"packages":[{"name":"acme/a"#,
        ] {
            assert!(packages(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn invalid_utf8_in_an_unprojected_field_is_not_a_catalog() {
        let bytes = b"{\"schema\":1,\"packages\":[],\"extra\":\"\xff\"}";
        assert!(packages(bytes).is_err());
    }

    #[test]
    fn a_bad_entry_invalidates_the_whole_catalog() {
        use serde_json::json;

        let version = json!({"version":"1.0.0", "revision":"0123456789abcdef"});
        let preview = json!({
            "version":"2.0.0-rc.1", "revision":"fedcba9876543210", "description":"Preview"
        });
        let entry = json!({"name":"acme/lib", "latest":"1.0.0", "versions":[preview, version]});
        let catalog = |entries| json!({"schema":1, "packages":entries}).to_string();
        assert!(packages(catalog(json!([entry])).as_bytes()).is_ok());
        for (path, value) in [
            ("/name", json!("")),
            ("/name", json!("Bad/lib")),
            ("/name", json!("acme/-lib")),
            ("/name", json!("acme/con")),
            ("/name", json!("nul/lib")),
            ("/versions", json!([])),
            ("/versions", json!([version, preview])),
            ("/versions", json!([version, version])),
            (
                "/versions/0",
                json!(["2.0.0-rc.1", "fedcba9876543210", "Preview"]),
            ),
            ("/versions/0", json!({"version":"2.0.0-rc.1"})),
            ("/versions/0/version", json!("invalid")),
            ("/versions/0/version", json!("2.0.0-rc.1+build")),
            ("/versions/0/revision", json!("abc")),
            ("/versions/0/description", json!(null)),
            ("/latest", json!("2.0.0-rc.1")),
            ("/latest", json!("1.1.0")),
        ] {
            let mut bad = entry.clone();
            *bad.pointer_mut(path).unwrap() = value;
            let text = catalog(json!([bad]));
            assert!(packages(text.as_bytes()).is_err(), "{text}");
        }
        for entries in [
            json!([["acme/lib", "1.0.0", [version]]]),
            json!([entry, entry]),
            json!([entry, {"name":"acme/a", "latest":"1.0.0", "versions":[version]}]),
            json!([entry, {"name":"other/lib", "latest":"bad", "versions":[version]}]),
        ] {
            let text = catalog(entries);
            assert!(packages(text.as_bytes()).is_err(), "{text}");
        }
        let previews = stored(&[
            ("acme", "lib", "1.0.0-alpha", None),
            ("acme", "lib", "1.0.0-beta", None),
        ]);
        assert_eq!(previews[0].version, "1.0.0-beta");
    }

    #[test]
    fn the_limit_cuts_the_list_but_not_the_total() {
        let names: Vec<String> = (0..150).map(|n| format!("p{n:03}")).collect();
        let rows: Vec<_> = names
            .iter()
            .map(|name| ("acme", name.as_str(), "1.0.0", None))
            .collect();
        let packages = stored(&rows);
        for (limit, shown) in [(None, 10), (Some("1"), 1), (Some("100"), 100)] {
            let query = parse_query(Some("p"), limit).unwrap();
            let answer: serde_json::Value =
                serde_json::from_str(&search_json(&packages, &query)).unwrap();
            assert_eq!(answer["total"], 150);
            assert_eq!(answer["packages"].as_array().unwrap().len(), shown);
            assert_eq!(answer["packages"][0]["name"], "acme/p000");
        }
    }

    #[test]
    fn a_query_needs_a_text_and_a_limit_in_range() {
        for limit in ["0", "101", "-1", "", "ten", "99999999999999999999"] {
            assert_eq!(
                parse_query(Some("fmt"), Some(limit)),
                Err(INVALID_LIMIT),
                "{limit:?}"
            );
        }
        for q in [None, Some("  ")] {
            assert_eq!(
                parse_query(q, None),
                Err(user_api::INVALID_SEARCH_QUERY),
                "{q:?}"
            );
        }
    }
}
