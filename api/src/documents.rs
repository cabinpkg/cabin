//! Composition of the JSON documents the read routes serve.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `config.json` for this registry. Exactly the fields the Cabin client's
/// `deny_unknown_fields` parser accepts (`docs/remote-registry.md`): adding a
/// field here requires a client release first.
#[derive(Serialize)]
struct ConfigDoc<'a> {
    schema: u32,
    kind: &'a str,
    packages: &'a str,
    archives: &'a str,
    #[serde(rename = "auth-required")]
    auth_required: bool,
    api: &'a str,
}

/// Renders `config.json`. `api_origin` is the **website** origin
/// (`WEB_ORIGIN`) the mutation and session routes live on - crates.io's
/// `"api": "https://crates.io"` discipline - never the index origin
/// serving this document.
#[allow(clippy::missing_panics_doc)] // serializing a `ConfigDoc` cannot fail
pub fn config_json(api_origin: &str) -> String {
    serde_json::to_string(&ConfigDoc {
        schema: 2,
        kind: "file-registry",
        packages: "packages",
        archives: "archives",
        // Private alpha: every read needs an admitted credential. The
        // read plane enforces that itself; this only tells clients.
        auth_required: true,
        api: api_origin,
    })
    .expect("config document serializes")
}

/// One composed version: the **current** revision the read plane
/// serves (`current_revisions`), as the glue hands it over.
#[derive(Debug)]
pub struct VersionRow {
    pub version: String,
    /// The served packaging revision's id.
    pub revision: String,
    /// The current revision's canonical index entry, stored verbatim
    /// at publish time.
    pub metadata_json: String,
    /// Current yanked state - overrides whatever the stored entry says.
    pub yanked: bool,
}

/// One **verified** revision of the package, for the per-version
/// `revisions` maps: superseded revisions stay listed so pinned
/// lockfiles keep fetching them.
#[derive(Debug)]
pub struct RevisionRow {
    pub version: String,
    pub revision: String,
    /// Canonical `sha256:<64 lowercase hex>` value, as stored.
    pub checksum: String,
    pub published_at: String,
    /// The revision's own canonical index entry, stored verbatim at
    /// publish time.
    pub metadata_json: String,
}

/// The entry fields resolution reads.  A revision whose values differ
/// from the served revision's carries its own as `resolution`, so a
/// lockfile pinning it resolves what its archive declares
/// (`package-index.md`, "Packaging revisions").
const RESOLUTION_FIELDS: [&str; 6] = [
    "dependencies",
    "build-dependencies",
    "build-script",
    "features",
    "standards",
    "links",
];

/// `value` as compact JSON text.  The composed documents are written
/// into one string rather than built as one tree.
fn json_text(value: impl Into<Value>) -> String {
    value.into().to_string()
}

/// Separates the next member or element from the one before it, in the
/// object or array `out` ends inside.
fn separate(out: &mut String) {
    // No JSON value ends in an opening bracket.
    if !out.ends_with(['{', '[']) {
        out.push(',');
    }
}

/// Opens the next member of the object `out` ends inside.
fn push_key(out: &mut String, key: &str) {
    separate(out);
    out.push_str(&json_text(key));
    out.push(':');
}

/// Composes `packages/<scope>/<name>.json` from each verified version's
/// current revision plus the package's full verified-revision set.
/// The stored canonical document's `schema` / `name` / `version`
/// envelope **and** its per-revision `checksum` / `source` fields are
/// stripped - the served entry carries them inside its `revisions` map
/// instead, and the client's index parser rejects unknown fields in
/// version entries (`package-index.md`).  Each entry's `yanked` field
/// is overwritten from its version row, its `revision` field names the
/// served revision, and its `revisions` map lists every verified
/// revision with its checksum, publish time, and canonical source
/// path, plus its own `resolution` when its stored entry's resolution
/// fields differ from the served revision's - which makes the document
/// schema 2, refused by clients that predate it.  Deterministic:
/// versions in lexicographic order, revisions in revision-id order.
///
/// # Errors
///
/// When a stored entry is not valid JSON or not a JSON object - an internal
/// invariant break the caller reports as a 500, never a client error.
// ponytail: lexicographic, not semver, order - the client treats `versions`
// as a map; switch to semver ordering if a consumer ever compares bytes with
// the local file registry.
pub fn package_json(
    scope: &str,
    package: &str,
    rows: &[VersionRow],
    revisions: &[RevisionRow],
) -> Result<String, String> {
    let name = format!("{scope}/{package}");
    let mut rows: Vec<&VersionRow> = rows.iter().collect();
    rows.sort_by(|a, b| a.version.cmp(&b.version));
    let mut document = String::from("{");
    push_key(&mut document, "schema");
    // One digit, raised below once an entry needs schema 2.
    let schema_at = document.len();
    document.push('1');
    push_key(&mut document, "name");
    document.push_str(&json_text(name.as_str()));
    push_key(&mut document, "versions");
    document.push('{');
    let mut schema = 1;
    for row in rows {
        let mut fields = stored_entry(&name, &row.version, &row.metadata_json)?;
        let current = resolution_fields(&fields);
        for stripped in [
            "schema",
            "name",
            "version",
            "checksum",
            "source",
            "revisions",
        ]
        .into_iter()
        .chain(DISPLAY_FIELDS)
        {
            // shift_remove: plain `remove` is a swap_remove under
            // `preserve_order` and would scramble the entry's key order.
            fields.shift_remove(stripped);
        }
        fields.insert("yanked".to_owned(), Value::Bool(row.yanked));
        fields.insert("revision".to_owned(), Value::String(row.revision.clone()));
        // `revisions` closes the entry, which `yanked` and `revision`
        // keep from being empty.
        push_key(&mut document, &row.version);
        document.push_str(&json_text(fields));
        document.pop();
        push_key(&mut document, "revisions");
        document.push('{');
        let mut current_listed = false;
        for revision in revisions.iter().filter(|r| r.version == row.version) {
            let path =
                crate::publish::source_path(scope, package, &revision.version, &revision.revision);
            let stored = stored_entry(&name, &revision.version, &revision.metadata_json)?;
            let mut listed = serde_json::json!({
                "checksum": revision.checksum,
                "published-at": revision.published_at,
                "source": {
                    "type": stored.get("source").map(|source| &source["type"]),
                    "path": path,
                    "format": "zip",
                },
            });
            if revision.revision != row.revision {
                let own = resolution_fields(&stored);
                if own != current {
                    listed["resolution"] = Value::Object(own);
                    schema = 2;
                }
            }
            current_listed |= revision.revision == row.revision;
            push_key(&mut document, &revision.revision);
            document.push_str(&json_text(listed));
        }
        if !current_listed {
            return Err(format!(
                "current revision {} of {name}@{} is missing from the verified revision set",
                row.revision, row.version
            ));
        }
        document.push_str("}}");
    }
    document.push_str("}}");
    if schema == 2 {
        document.replace_range(schema_at..=schema_at, "2");
    }
    Ok(document)
}

fn stored_entry(name: &str, version: &str, json: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str(json) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err(format!(
            "stored metadata for {name}@{version} is not a JSON object"
        )),
        Err(err) => Err(format!(
            "stored metadata for {name}@{version} is not valid JSON: {err}"
        )),
    }
}

fn resolution_fields(entry: &Map<String, Value>) -> Map<String, Value> {
    RESOLUTION_FIELDS
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), entry.get(*field)?.clone())))
        .collect()
}

/// One row of the catalog read (`sql::CATALOG_VERSIONS`): a verified,
/// non-yanked version's current revision.
#[derive(Debug, Deserialize)]
pub struct CatalogRow {
    pub scope: String,
    pub name: String,
    pub version: String,
    pub revision: String,
    /// The current revision's canonical entry, stored verbatim at
    /// publish time.
    pub metadata_json: String,
}

/// Fields copied verbatim from a stored version. `upstream` is projected separately.
const CATALOG_FIELDS: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "build-dependencies",
    "features",
    "license",
];

/// Catalog only. Sparse index readers reject unknown fields.
const DISPLAY_FIELDS: [&str; 7] = [
    "description",
    "repository",
    "homepage",
    "documentation",
    "readme",
    "license-file",
    "keywords",
];

/// The most metadata the catalog is composed from. The rows and the
/// document are held in memory together, and unlike a package's
/// (`quota::MAX_PACKAGE_METADATA_BYTES`) their sum has no limit when a
/// version is published. Composing at this limit peaked at 21 to 32 MiB
/// in a native build; the runtime's own copies come on top, and all
/// requests of an instance share its 128 MB.
pub const MAX_CATALOG_METADATA_BYTES: u64 = 8 * 1024 * 1024;

/// Bound the rendered object as well as its inputs. Each cold catalog
/// read or search buffers and parses the whole object. The original
/// search projection parsed 9 MiB with 12 MiB of
/// `WebAssembly` memory and 35 ms under V8.
pub const MAX_CATALOG_BYTES: u64 = 8 * 1024 * 1024;

/// Check before replacing the last good catalog and before buffering a GET.
///
/// # Errors
///
/// An empty object is not a catalog, even when there are no packages.
pub fn check_catalog_bytes(bytes: u64) -> Result<(), String> {
    if bytes == 0 || bytes > MAX_CATALOG_BYTES {
        return Err(format!(
            "the catalog has {bytes} bytes, expected 1 to {MAX_CATALOG_BYTES}"
        ));
    }
    Ok(())
}

/// Whether the catalog can be composed from `bytes` of metadata.
///
/// # Errors
///
/// When they are over [`MAX_CATALOG_METADATA_BYTES`].
pub fn check_catalog_size(bytes: u64) -> Result<(), String> {
    if bytes > MAX_CATALOG_METADATA_BYTES {
        return Err(format!(
            "the catalog's versions hold {bytes} bytes of metadata, over the limit of \
             {MAX_CATALOG_METADATA_BYTES}"
        ));
    }
    Ok(())
}

/// Composes `catalog.json`: every package with a verified, non-yanked
/// version, by canonical name, each with `latest` and its versions in
/// descending `SemVer` precedence.  `latest` is the greatest version
/// without a pre-release tag - what a `*` requirement resolves to - or,
/// for a package with only pre-releases, the greatest of those.  Each
/// version carries its served packaging revision, the catalog and display fields
/// its stored entry has, and the `url` and `checksum` of its `upstream`
/// block; nothing else of the stored entry is exposed.
///
/// # Errors
///
/// When a stored version is not `SemVer`, a stored entry is not a JSON
/// object, or the result exceeds the readers' limit.
pub fn catalog_json(rows: &[CatalogRow]) -> Result<String, String> {
    // Ordered ahead of composing, so each entry is written where it goes.
    let mut packages: BTreeMap<String, Vec<(semver::Version, &CatalogRow)>> = BTreeMap::new();
    for row in rows {
        let name = format!("{}/{}", row.scope, row.name);
        let precedence = semver::Version::parse(&row.version)
            .map_err(|err| format!("stored version {name}@{} is not SemVer: {err}", row.version))?;
        packages.entry(name).or_default().push((precedence, row));
    }
    let mut document = String::from("{");
    push_key(&mut document, "schema");
    document.push('1');
    push_key(&mut document, "packages");
    document.push('[');
    for (name, mut versions) in packages {
        versions.sort_by(|a, b| b.0.cmp(&a.0));
        let latest = versions[latest_index(versions.iter().map(|(v, _)| v))].1;
        separate(&mut document);
        document.push('{');
        push_key(&mut document, "name");
        document.push_str(&json_text(name.as_str()));
        push_key(&mut document, "latest");
        document.push_str(&json_text(latest.version.as_str()));
        push_key(&mut document, "versions");
        document.push('[');
        for (_, row) in versions {
            let entry = catalog_entry(&name, row)?;
            separate(&mut document);
            document.push_str(&json_text(entry));
        }
        document.push_str("]}");
    }
    document.push_str("]}");
    check_catalog_bytes(document.len() as u64)?;
    Ok(document)
}

/// In a nonempty group in descending precedence order, choose the first
/// stable release, falling back to the highest pre-release.
pub(crate) fn latest_index<'a>(mut versions: impl Iterator<Item = &'a semver::Version>) -> usize {
    versions
        .position(|version| version.pre.is_empty())
        .unwrap_or(0)
}

/// The catalog's view of one stored entry.
fn catalog_entry(name: &str, row: &CatalogRow) -> Result<Map<String, Value>, String> {
    let stored = stored_entry(name, &row.version, &row.metadata_json)?;
    let mut entry = Map::new();
    entry.insert("version".to_owned(), Value::String(row.version.clone()));
    entry.insert("revision".to_owned(), Value::String(row.revision.clone()));
    for field in CATALOG_FIELDS.into_iter().chain(DISPLAY_FIELDS) {
        if let Some(value) = stored.get(field) {
            entry.insert(field.to_owned(), value.clone());
        }
    }
    if let Some(Value::Object(upstream)) = stored.get("upstream") {
        let projected = upstream
            .iter()
            .filter(|(key, _)| matches!(key.as_str(), "url" | "checksum"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        entry.insert("upstream".to_owned(), Value::Object(projected));
    }
    Ok(entry)
}

/// Keep published bytes separate from older deployments' cached D1
/// renderings, which can include unpublished changes.
pub const CATALOG_CACHE_URL: &str = "https://registry.cabinpkg.com/__cache/published-catalog.json";

/// The package documents' and the catalog's edge-cache TTL, and how long
/// an instance answers searches before it reads the catalog again, unless
/// the `PACKAGE_CACHE_TTL_SECS` env var overrides it (0 disables both;
/// the smoke test pins 0). The Cache API is per colo and nothing purges
/// it. For the catalog this delay comes on top of publication lag.
pub const PACKAGE_CACHE_TTL_SECS: u64 = 60;

/// The synthetic edge-cache identity of `/packages/<scope>/<name>.json`,
/// built only from the route's validated components - never the request
/// URL or its query string. `/` is in neither grammar, so distinct
/// packages never share an entry. Like the archive cache's key it is no
/// route, so the entry is reachable only through the read handler,
/// after its credential check and read gate.
pub fn package_cache_url(scope: &str, name: &str) -> String {
    format!("https://registry.cabinpkg.com/__cache/packages/{scope}/{name}.json")
}

/// The `Cache-Control` for the stored copy of a composed-document
/// response, or `None` when it must not be stored. Only the composed
/// document and the unknown-package `404` are stored, so a transient
/// `500` never outlives its cause.
pub fn package_cache_control(status: u16, ttl_secs: u64) -> Option<String> {
    (ttl_secs > 0 && matches!(status, 200 | 404)).then(|| format!("public, max-age={ttl_secs}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::{Route, match_route};

    #[test]
    fn package_cache_keys_map_back_to_exactly_their_identity() {
        // A key that parses back to its own (scope, name) is never shared,
        // including by pairs whose concatenations or folded names agree.
        for (scope, name) in [("ab", "c"), ("a", "bc"), ("a", "b-c"), ("a", "b_c")] {
            let url = package_cache_url(scope, name);
            let path = url.strip_prefix("https://registry.cabinpkg.com").unwrap();
            assert_eq!(
                match_route(path),
                None,
                "the cache key must not be servable"
            );
            assert_eq!(
                match_route(path.strip_prefix("/__cache").unwrap()),
                Some(Route::Package { scope, name })
            );
        }
    }

    fn catalog_row(
        scope: &str,
        name: &str,
        version: &str,
        revision: &str,
        metadata_json: &str,
    ) -> CatalogRow {
        CatalogRow {
            scope: scope.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            revision: revision.to_owned(),
            metadata_json: metadata_json.to_owned(),
        }
    }

    #[test]
    fn catalog_keeps_build_dependencies_on_their_declaring_version() {
        let tools = serde_json::json!({
            "demo/gen": "^3",
            "demo/extra": {"version":"^4","features":["extra"],"default-features":false}
        });
        let current = serde_json::json!({"dependencies": {}, "build-dependencies": tools});
        let rows = [
            catalog_row("demo", "audit", "1.2.3", REV_B, &current.to_string()),
            catalog_row("demo", "audit", "1.0.0", REV_A, r#"{"dependencies":{}}"#),
        ];
        let doc: Value = serde_json::from_str(&catalog_json(&rows).unwrap()).unwrap();
        let versions = &doc["packages"][0]["versions"];
        assert_eq!(versions[0]["build-dependencies"], tools);
        assert!(versions[1].get("build-dependencies").is_none());
    }

    #[test]
    fn catalog_orders_by_precedence_and_exposes_only_the_rendered_fields() {
        let upstream_sum = format!("sha256:{}", "a".repeat(64));
        let full = format!(
            r#"{{"schema":1,"name":"fmtlib/fmt","version":"1.10.0","dependencies":{{"acme/zlib":"^1.3"}},"dev-dependencies":{{"acme/doctest":{{"version":"^2","features":["x"]}}}},"system-dependencies":{{"pthread":{{"version":"","dependency_kind":"normal","target":"os = \"linux\""}}}},"features":{{"default":["simd"],"simd":[]}},"license":"MIT","profiles":{{"dev":{{}}}},"standards":{{"targets":{{}}}},"links":{{"fmt":"fmt"}},"upstream":{{"url":"https://example.com/fmt.tar.gz","checksum":"{upstream_sum}","format":"tar.gz","strip-prefix":"fmt-1.10.0"}},"yanked":false,"checksum":"sha256:{}","source":{{"type":"archive","path":"p","format":"zip"}}}}"#,
            "b".repeat(64)
        );
        let bare = r#"{"dependencies":{}}"#;
        // Rows arrive in table order; the catalog sorts names bytewise and
        // versions by SemVer precedence, where `1.10.0` outranks `1.9.0`
        // and `alpha.10` outranks `alpha.2`.
        let rows = [
            catalog_row("fmtlib", "fmt", "1.9.0", REV_A, bare),
            catalog_row("fmtlib", "fmt", "1.11.0-rc.1", REV_A, bare),
            catalog_row("fmtlib", "fmt", "1.10.0", REV_B, &full),
            catalog_row("acme", "only-pre", "1.0.0-alpha.2", REV_A, bare),
            catalog_row("acme", "only-pre", "1.0.0-alpha.10", REV_B, bare),
        ];
        // `latest` skips the newer pre-release while a release exists,
        // and falls back to the greatest pre-release when none does.
        let expected = format!(
            r#"{{"schema":1,"packages":[{{"name":"acme/only-pre","latest":"1.0.0-alpha.10","versions":[{{"version":"1.0.0-alpha.10","revision":"{REV_B}","dependencies":{{}}}},{{"version":"1.0.0-alpha.2","revision":"{REV_A}","dependencies":{{}}}}]}},{{"name":"fmtlib/fmt","latest":"1.10.0","versions":[{{"version":"1.11.0-rc.1","revision":"{REV_A}","dependencies":{{}}}},{{"version":"1.10.0","revision":"{REV_B}","dependencies":{{"acme/zlib":"^1.3"}},"dev-dependencies":{{"acme/doctest":{{"version":"^2","features":["x"]}}}},"features":{{"default":["simd"],"simd":[]}},"license":"MIT","upstream":{{"url":"https://example.com/fmt.tar.gz","checksum":"{upstream_sum}"}}}},{{"version":"1.9.0","revision":"{REV_A}","dependencies":{{}}}}]}}]}}"#
        );
        assert_eq!(catalog_json(&rows).unwrap(), expected);
        assert_eq!(catalog_json(&[]).unwrap(), r#"{"schema":1,"packages":[]}"#);
    }

    #[test]
    fn display_fields_reach_the_catalog_but_never_the_sparse_index() {
        let display = serde_json::json!({
            "description":"Parse UTF-8 — café",
            "repository":"https://example.org/code",
            "homepage":"https://example.org/",
            "documentation":"https://example.org/docs",
            "readme":"README.md",
            "license-file":"LICENSES/other.txt",
            "keywords":["text","c++"]
        });
        let mut stored = display.clone();
        stored["license"] = Value::from("MIT");
        stored["dependencies"] = serde_json::json!({});
        let current = stored.to_string();
        let previous = r#"{"license":"MIT","dependencies":{}}"#;
        let catalog = catalog_json(&[
            catalog_row("demo", "text", "1.0.0", REV_A, previous),
            catalog_row("demo", "text", "2.0.0", REV_B, &current),
        ])
        .unwrap();
        let catalog: Value = serde_json::from_str(&catalog).unwrap();
        let versions = &catalog["packages"][0]["versions"];
        let prior = RevisionRow {
            metadata_json: previous.to_owned(),
            ..revision("2.0.0", REV_A, 'a')
        };
        let latest = RevisionRow {
            metadata_json: current,
            ..revision("2.0.0", REV_B, 'b')
        };
        let index = package_json(
            "demo",
            "text",
            &[row("2.0.0", REV_B, &latest.metadata_json, false)],
            &[prior, latest],
        )
        .unwrap();
        let index: Value = serde_json::from_str(&index).unwrap();
        assert_eq!(index["schema"], 1);
        let entry = &index["versions"]["2.0.0"];
        let prior = &entry["revisions"][REV_A];
        assert!(prior.is_object() && prior.get("resolution").is_none());
        assert_eq!(entry["license"], "MIT");
        assert_eq!(versions[1]["version"], "1.0.0");
        for (field, value) in display.as_object().unwrap() {
            assert_eq!(&versions[0][field], value);
            assert!(versions[1].get(field).is_none());
            assert!(entry.get(field).is_none());
        }
    }

    #[test]
    fn catalog_rejects_corrupt_stored_rows() {
        let err = catalog_json(&[catalog_row("a", "b", "1.0", REV_A, "{}")]).unwrap_err();
        assert!(err.contains("a/b@1.0 is not SemVer"), "err: {err}");
        let err = catalog_json(&[catalog_row("a", "b", "1.0.0", REV_A, "[]")]).unwrap_err();
        assert!(err.contains("not a JSON object"), "err: {err}");
    }

    #[test]
    fn only_documents_and_unknown_packages_are_cached() {
        for status in [200, 404] {
            assert_eq!(
                package_cache_control(status, 60).as_deref(),
                Some("public, max-age=60")
            );
        }
        assert_eq!(package_cache_control(500, 60), None);
        assert_eq!(package_cache_control(200, 0), None);
    }

    #[test]
    fn config_json_matches_the_contract_byte_for_byte() {
        // The `api` field names the website origin, not the index origin.
        assert_eq!(
            config_json("https://cabinpkg.com"),
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives","auth-required":true,"api":"https://cabinpkg.com"}"#
        );
    }

    const REV_A: &str = "aaaaaaaaaaaaaaaa";
    const REV_B: &str = "bbbbbbbbbbbbbbbb";

    fn row(version: &str, revision: &str, metadata_json: &str, yanked: bool) -> VersionRow {
        VersionRow {
            version: version.to_owned(),
            revision: revision.to_owned(),
            metadata_json: metadata_json.to_owned(),
            yanked,
        }
    }

    fn revision(version: &str, revision: &str, seed: char) -> RevisionRow {
        RevisionRow {
            version: version.to_owned(),
            revision: revision.to_owned(),
            checksum: format!(
                "sha256:{}",
                std::iter::repeat_n(seed, 64).collect::<String>()
            ),
            published_at: format!("2026-01-01T00:00:0{seed}Z"),
            metadata_json: r#"{"dependencies":{},"source":{"type":"archive"}}"#.to_owned(),
        }
    }

    #[test]
    fn package_json_overrides_yanked_and_composes_the_revision_map() {
        let stored = r#"{"dependencies":{},"yanked":false,"checksum":"sha256:aa","source":{"type":"archive","path":"x.zip","format":"zip"}}"#;
        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_A, stored, true)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let entry = &value["versions"]["1.0.0"];
        // The row state wins over the stored `yanked`, and the stored
        // per-revision `checksum` / `source` fields are stripped in
        // favor of the composed `revisions` map.
        assert_eq!(entry["yanked"], true);
        assert!(entry.get("checksum").is_none(), "{body}");
        assert!(entry.get("source").is_none(), "{body}");
        assert_eq!(entry["revision"], REV_A);
        let rev = &entry["revisions"][REV_A];
        assert_eq!(rev["checksum"], format!("sha256:{}", "a".repeat(64)));
        assert_eq!(rev["published-at"], "2026-01-01T00:00:0aZ");
        assert_eq!(
            rev["source"]["path"],
            format!("../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-{REV_A}.zip")
        );
        assert_eq!(rev["source"]["type"], "archive");
        assert_eq!(rev["source"]["format"], "zip");
    }

    #[test]
    fn package_json_strips_the_canonical_envelope_from_stored_entries() {
        // Publish stores the canonical per-version document verbatim, so
        // stored entries carry the `schema`/`name`/`version` envelope; the
        // served version entry must not (the client's index parser rejects
        // unknown fields in version entries).
        let stored = r#"{"schema":1,"name":"fmtlib/fmt","version":"1.0.0","dependencies":{},"yanked":false,"checksum":"sha256:aa","source":{"type":"archive","path":"x.zip","format":"zip"}}"#;
        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_A, stored, false)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let entry = &value["versions"]["1.0.0"];
        for stripped in ["schema", "name", "version", "checksum", "source"] {
            assert!(entry.get(stripped).is_none(), "{stripped} leaked: {body}");
        }
        assert_eq!(entry["dependencies"], serde_json::json!({}));
    }

    /// A superseded verified revision stays listed beside the current
    /// one - that is the fetchability guarantee for pinned lockfiles -
    /// while pending/rejected rows never reach this function at all
    /// (the queries filter them).
    #[test]
    fn package_json_lists_superseded_revisions_beside_the_current_one() {
        let stored = r#"{"dependencies":{}}"#;
        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_B, stored, false)],
            &[revision("1.0.0", REV_A, 'a'), revision("1.0.0", REV_B, 'b')],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let entry = &value["versions"]["1.0.0"];
        assert_eq!(entry["revision"], REV_B);
        let revisions = entry["revisions"].as_object().unwrap();
        assert_eq!(revisions.len(), 2);
        assert_eq!(
            revisions[REV_A]["checksum"],
            format!("sha256:{}", "a".repeat(64))
        );
    }

    /// The served version entry carries the stored `license`, so a
    /// client reads it without downloading the archive.
    #[test]
    fn package_json_serves_the_stored_license() {
        let license = "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)";
        let stored = format!(r#"{{"dependencies":{{}},"license":"{license}"}}"#);
        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_A, &stored, false)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["versions"]["1.0.0"]["license"], license);
    }

    /// A superseded revision whose resolution fields differ from the
    /// served revision's carries its own, and the document becomes
    /// schema 2; a revision that agrees carries none.
    #[test]
    fn package_json_gives_superseded_revisions_their_own_resolution() {
        let current = r#"{"dependencies":{"acme/b":"^1"},"links":{"z":"z"}}"#;
        let rev_c = "cccccccccccccccc";
        let mut first = revision("1.0.0", REV_A, 'a');
        first.metadata_json = r#"{"dependencies":{},"build-dependencies":{"acme/gen":"^1"},"build-script":"build.c","features":{"default":[]}}"#.to_owned();
        let mut agreeing = revision("1.0.0", rev_c, 'c');
        agreeing.metadata_json = current.to_owned();
        let revisions = [first, revision("1.0.0", REV_B, 'b'), agreeing];
        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_B, current, false)],
            &revisions,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["schema"], 2);
        let listed = &value["versions"]["1.0.0"]["revisions"];
        assert_eq!(
            listed[REV_A]["resolution"],
            serde_json::json!({
                "dependencies": {},
                "build-dependencies": {"acme/gen": "^1"},
                "build-script": "build.c",
                "features": {"default": []},
            })
        );
        assert!(listed[REV_B].get("resolution").is_none(), "{body}");
        assert!(listed[rev_c].get("resolution").is_none(), "{body}");

        let body = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_B, current, false)],
            &[revision("1.0.0", REV_B, 'b')],
        )
        .unwrap();
        assert!(body.starts_with(r#"{"schema":1,"#), "{body}");
    }

    /// A current revision missing from the verified set is an internal
    /// invariant break, reported as an error (the caller 500s).
    #[test]
    fn package_json_rejects_a_current_revision_outside_the_verified_set() {
        let err = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_B, r#"{"dependencies":{}}"#, false)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap_err();
        assert!(
            err.contains("missing from the verified revision set"),
            "{err}"
        );
    }

    /// Each revision is listed as what it was published as: a version
    /// republished as a recipe keeps its superseded source archive.
    #[test]
    fn package_json_lists_each_revision_under_its_own_source_type() {
        let mut recipe = revision("1.0.0", REV_B, 'b');
        recipe.metadata_json = r#"{"dependencies":{},"source":{"type":"recipe"}}"#.to_owned();
        let body = package_json(
            "cabin-ports",
            "fmt",
            &[row("1.0.0", REV_B, &recipe.metadata_json, false)],
            &[revision("1.0.0", REV_A, 'a'), recipe],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let revisions = &value["versions"]["1.0.0"]["revisions"];
        assert_eq!(revisions[REV_A]["source"]["type"], "archive");
        assert_eq!(revisions[REV_B]["source"]["type"], "recipe");
    }

    #[test]
    fn package_json_orders_versions_deterministically() {
        let rows = [
            row("2.0.0", REV_A, r#"{"a":1}"#, false),
            row("1.0.0", REV_A, r#"{"a":2}"#, false),
            row("1.0.0-rc.1", REV_A, r#"{"a":3}"#, false),
        ];
        let revisions = [
            revision("2.0.0", REV_A, 'a'),
            revision("1.0.0", REV_A, 'a'),
            revision("1.0.0-rc.1", REV_A, 'a'),
        ];
        let body = package_json("fmtlib", "fmt", &rows, &revisions).unwrap();
        let expected_order = ["1.0.0", "1.0.0-rc.1", "2.0.0"];
        let positions: Vec<usize> = expected_order
            .iter()
            .map(|v| body.find(&format!("\"{v}\":")).unwrap())
            .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "body: {body}");
    }

    /// The composed documents are cached and compared by their bytes:
    /// member order, string escapes, and number spellings included.
    #[test]
    fn composed_documents_keep_their_bytes() {
        let old = r#"{"schema":1,"name":"a/b","version":"1.0.0","dependencies":{},"features":{"q\"é\u0001/":[1.5,18446744073709551615,-7,true,null]},"source":{"type":"archive"}}"#;
        let new = r#"{ "schema": 1, "keywords": ["z", "a"], "dependencies": {"a/c": "^1"}, "readme": "README.md", "license": "MIT", "description": "\"é\"", "upstream": {"url": "https://x/y", "format": "zip", "checksum": "sha256:00"}, "source": {"type": "recipe"} }"#;
        let other = r#"{"dependencies":{},"source":{"type":"archive"}}"#;
        let mut superseded = revision("1.0.0", REV_A, 'a');
        superseded.metadata_json = old.to_owned();
        let mut served = revision("1.0.0", REV_B, 'b');
        served.metadata_json = new.to_owned();
        let mut later = revision("2.0.0", REV_A, 'c');
        later.metadata_json = other.to_owned();
        let body = package_json(
            "a",
            "b",
            &[
                row("2.0.0", REV_A, other, true),
                row("1.0.0", REV_B, new, false),
            ],
            &[superseded, served, later],
        )
        .unwrap();
        let expected = concat!(
            r#"{"schema":2,"name":"a/b","versions":{"1.0.0":{"dependencies":{"a/c":"^1"},"license":"MIT","#,
            r#""upstream":{"url":"https://x/y","format":"zip","checksum":"sha256:00"},"yanked":false,"#,
            r#""revision":"{B}","revisions":{"{A}":{"checksum":"sha256:{a}","published-at":"2026-01-01T00:00:0aZ","#,
            r#""source":{"type":"archive","path":"../../archives/a/b/a-b-1.0.0-{A}.zip","format":"zip"},"#,
            r#""resolution":{"dependencies":{},"features":{"q\"é\u0001/":[1.5,18446744073709551615,-7,true,null]}}},"#,
            r#""{B}":{"checksum":"sha256:{b}","published-at":"2026-01-01T00:00:0bZ","#,
            r#""source":{"type":"recipe","path":"../../archives/a/b/a-b-1.0.0-{B}.zip","format":"zip"}}}},"#,
            r#""2.0.0":{"dependencies":{},"yanked":true,"revision":"{A}","revisions":{"{A}":{"checksum":"sha256:{c}","#,
            r#""published-at":"2026-01-01T00:00:0cZ","#,
            r#""source":{"type":"archive","path":"../../archives/a/b/a-b-2.0.0-{A}.zip","format":"zip"}}}}}}"#,
        )
        .replace("{A}", REV_A)
        .replace("{B}", REV_B)
        .replace("{a}", &"a".repeat(64))
        .replace("{b}", &"b".repeat(64))
        .replace("{c}", &"c".repeat(64));
        assert_eq!(body, expected);

        let body = catalog_json(&[
            catalog_row("a", "c", "1.0.0-rc.1", REV_A, "{}"),
            catalog_row("a", "b", "1.0.0", REV_A, old),
            catalog_row("a", "b", "2.0.0", REV_A, new),
        ])
        .unwrap();
        let expected = concat!(
            r#"{"schema":1,"packages":[{"name":"a/b","latest":"2.0.0","versions":["#,
            r#"{"version":"2.0.0","revision":"{A}","dependencies":{"a/c":"^1"},"license":"MIT","#,
            r#""description":"\"é\"","readme":"README.md","keywords":["z","a"],"#,
            r#""upstream":{"url":"https://x/y","checksum":"sha256:00"}},"#,
            r#"{"version":"1.0.0","revision":"{A}","dependencies":{},"features":{"q\"é\u0001/":[1.5,18446744073709551615,-7,true,null]}}]},"#,
            r#"{"name":"a/c","latest":"1.0.0-rc.1","versions":[{"version":"1.0.0-rc.1","revision":"{A}"}]}]}"#,
        )
        .replace("{A}", REV_A);
        assert_eq!(body, expected);
    }

    #[test]
    fn a_catalog_over_the_limit_is_refused_with_its_size() {
        assert_eq!(check_catalog_size(MAX_CATALOG_METADATA_BYTES), Ok(()));
        let err = check_catalog_size(MAX_CATALOG_METADATA_BYTES + 1).unwrap_err();
        assert!(err.contains("8388609 bytes"), "err: {err}");
    }

    #[test]
    fn publication_rejects_a_catalog_larger_than_the_read_limit() {
        assert!(check_catalog_bytes(0).is_err());
        assert_eq!(check_catalog_bytes(MAX_CATALOG_BYTES), Ok(()));
        let len = usize::try_from(MAX_CATALOG_BYTES).unwrap() - 32;
        let entry = format!(r#"{{"description":"{}"}}"#, "x".repeat(len));
        assert!(check_catalog_size(entry.len() as u64).is_ok());
        let row = catalog_row("acme", "demo", "1.0.0", REV_A, &entry);
        assert!(catalog_json(&[row]).unwrap_err().contains("bytes"));
    }

    #[test]
    fn package_json_rejects_non_object_metadata() {
        let err = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_A, "[1,2]", false)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap_err();
        assert!(err.contains("fmt@1.0.0"), "err: {err}");
        let err = package_json(
            "fmtlib",
            "fmt",
            &[row("1.0.0", REV_A, "not json", false)],
            &[revision("1.0.0", REV_A, 'a')],
        )
        .unwrap_err();
        assert!(err.contains("not valid JSON"), "err: {err}");
    }
}
