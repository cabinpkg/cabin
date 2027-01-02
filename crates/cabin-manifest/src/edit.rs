//! Format-preserving editing of `cabin.toml` dependency tables.
//!
//! Inserting or deleting an entry of a dependency table must not
//! disturb the rest of the manifest.  The serde-based parser in the
//! crate's `parse` module is lossy (it discards comments, ordering, and
//! whitespace), so this module wraps [`toml_edit`]'s document model
//! instead, which round-trips formatting and comments.
//!
//! The keys written here must stay in step with the parsing schema in
//! the `raw` and `parse::dependency` modules; keeping both in the same
//! crate is deliberate so a schema change touches one place.  The
//! workspace-marker rewrite
//! ([`normalize_workspace_markers`]) lives here for the same reason:
//! the `{ workspace = true }` marker shapes it rewrites must stay in
//! step with the marker shapes the parser accepts.

use cabin_core::{Condition, FeatureEntry, hide_credentials, merge_names};
use thiserror::Error;
use toml_edit::visit_mut::{self, VisitMut};
use toml_edit::{Array, Decor, InlineTable, Item, Key, RawString, Table, Value};
use vstd::prelude::*;

pub use toml_edit::DocumentMut;

use crate::ManifestError;

/// Errors returned while editing a manifest document.
#[derive(Debug, Error)]
pub enum EditError {
    /// The manifest text was not valid TOML.
    #[error("failed to parse manifest: {0}")]
    Parse(String),
    /// A dependency table key was present but held a non-table value
    /// (e.g. `dependencies = 5`).
    #[error("`{table}` exists in the manifest but is not a table")]
    NotATable {
        /// The offending table header.
        table: String,
    },
    /// Another table of the same kind already declares the dependency.
    /// Per kind, a package declares a name once, whatever the conditions.
    #[error(
        "`{name}` is already declared in `[{place}]`, and `[{wanted}]` cannot declare it again; \
         edit that entry"
    )]
    DeclaredElsewhere {
        /// The dependency's name.
        name: String,
        /// The table that declares it.
        place: Place,
        /// The table the edit was for.
        wanted: Place,
    },
    /// See [`check_condition_order`].
    #[error(
        "the edit would change the order of the `cfg(...)` keys in the manifest, which decides \
         between conflicting settings; edit it by hand, and keep a header of each condition, such \
         as an empty `[target.'cfg(...)'.dependencies]`, where it first appears"
    )]
    ReordersConditions,
    /// A `{ workspace = true }` `[package]` marker had no resolved
    /// value to substitute.  Indicates the package was staged
    /// without being loaded through `cabin-workspace`.
    #[error("`{field}` uses `workspace = true` but no resolved workspace value was provided")]
    MissingResolvedField {
        /// The marker-bearing `[package]` field.
        field: &'static str,
    },
    /// A `{ workspace = true }` dependency marker had no matching
    /// requirement in the workspace table.  Indicates the package
    /// was staged without the workspace root's
    /// `[workspace.dependencies]` strings.
    #[error(
        "dependency `{name}` uses `workspace = true` but no workspace requirement was provided"
    )]
    MissingWorkspaceDependency {
        /// The marker-bearing dependency name.
        name: String,
    },
}

/// Which dependency table an edit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum DepTable {
    /// `[dependencies]`.
    Normal,
    /// `[dev-dependencies]`.
    Dev,
    /// `[build-dependencies]`.
    Build,
}

impl DepTable {
    /// The TOML table header this kind maps to.
    #[must_use]
    pub fn header(self) -> &'static str {
        match self {
            DepTable::Normal => "dependencies",
            DepTable::Dev => "dev-dependencies",
            DepTable::Build => "build-dependencies",
        }
    }
}

/// A dependency table of a manifest: the one of its kind for every
/// platform, or the one in a `[target.'cfg(..)']` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub table: DepTable,
    /// The key under `target`.
    pub condition: Option<String>,
}

impl From<DepTable> for Place {
    fn from(table: DepTable) -> Self {
        Self {
            table,
            condition: None,
        }
    }
}

impl Place {
    /// The table for the platforms that `condition`, a `cfg(..)`
    /// expression, matches.  Where `doc` has tables for the same
    /// condition, however it is spaced, it is one of them: the one with
    /// this spelling, else the first.
    ///
    /// Verus proves which conditions reference a feature or a compiler.
    /// It has no model of the parser and of the document, whose keys the
    /// choice compares as text; `an_edit_goes_to_the_table_of_its_condition`
    /// covers both.
    ///
    /// # Errors
    /// Returns the error the manifest would fail to load with, when
    /// `condition` does not parse or depends on a feature or a compiler.
    pub fn on_platform(
        table: DepTable,
        condition: &str,
        doc: &DocumentMut,
    ) -> Result<Self, ManifestError> {
        let wanted =
            Condition::parse_cfg(condition).map_err(|source| ManifestError::InvalidTargetCfg {
                raw: condition.to_owned(),
                source,
            })?;
        if wanted.references_feature() {
            return Err(ManifestError::FeatureConditionNotAllowedHere {
                condition: wanted.to_string(),
                table: table.header(),
            });
        }
        if wanted.references_compiler() {
            return Err(ManifestError::CompilerConditionNotAllowedHere {
                condition: wanted.to_string(),
                table: table.header(),
            });
        }
        let targets = doc.get("target").and_then(Item::as_table_like);
        let key = targets
            .into_iter()
            .flat_map(toml_edit::TableLike::iter)
            .map(|(key, _)| key)
            .filter(|key| Condition::parse_cfg(key).is_ok_and(|there| there == wanted))
            .min_by_key(|key| *key != condition)
            .unwrap_or(condition.trim());
        Ok(Self {
            table,
            condition: Some(key.to_owned()),
        })
    }

    /// The keys that lead to the table from the top of the document.
    fn keys(&self) -> Vec<&str> {
        let condition = self.condition.iter().flat_map(|key| ["target", key]);
        condition.chain([self.table.header()]).collect()
    }
}

/// The table's header, such as `dependencies` or
/// `target.'cfg(family = "unix")'.dev-dependencies`.
impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(condition) = &self.condition {
            write!(f, "target.'{condition}'.")?;
        }
        f.write_str(self.table.header())
    }
}

fn not_a_table(keys: &[&str]) -> EditError {
    EditError::NotATable {
        table: keys.join("."),
    }
}

/// What a manifest says about a dependency besides declaring it.
#[derive(Clone, Copy)]
#[verus_verify]
enum Use {
    /// `dep:x` of a feature.
    Enable,
    /// `x/feature` of a feature.
    Request,
    /// `x` or `x:target` in the `deps` of a target; `dev_only` when that
    /// is a test or an example.
    Link { dev_only: bool },
}

verus! {

/// Whether to restore CRLF after rendering an edited manifest. Mixed
/// endings and a file with no line breaks keep the renderer's LF.
#[must_use]
pub fn uses_crlf(text: &[u8]) -> (crlf: bool)
    ensures
        crlf <==> {
            &&& exists|i: int| 0 <= i < text@.len() && #[trigger] text@[i] == b'\n'
            &&& forall|i: int| 0 <= i < text@.len() && #[trigger] text@[i] == b'\n'
                ==> i > 0 && text@[i - 1] == b'\r'
        },
{
    let mut seen = false;
    let mut i = 0;
    while i < text.len()
        invariant
            i <= text.len(),
            seen <==> exists|j: int| 0 <= j < i && #[trigger] text@[j] == b'\n',
            forall|j: int| 0 <= j < i && #[trigger] text@[j] == b'\n'
                ==> j > 0 && text@[j - 1] == b'\r',
        decreases text.len() - i,
    {
        if text[i] == b'\n' {
            if i == 0 || text[i - 1] != b'\r' {
                return false;
            }
            seen = true;
        }
        i += 1;
    }
    seen
}

impl DepTable {
    /// The table the `--dev` and `--build` flags name.  A caller passes
    /// one of them at most.
    #[must_use]
    pub fn from_flags(dev: bool, build: bool) -> (table: Self)
        ensures
            !dev && !build ==> table is Normal,
            dev && !build ==> table is Dev,
            build && !dev ==> table is Build,
    {
        if dev {
            Self::Dev
        } else if build {
            Self::Build
        } else {
            Self::Normal
        }
    }

    /// Whether a target's `deps` can name what this table declares.
    /// Build dependencies reach build scripts only.
    #[must_use]
    pub fn links_to_targets(self) -> (links: bool)
        ensures
            links == !(self is Build),
    {
        !matches!(self, Self::Build)
    }

    /// Whether `used` works with a declaration in this table alone.
    ///
    /// Features resolve for a plain build, where no dev dependency
    /// counts, and `dep:x` needs an optional one.  Dev dependencies
    /// link into tests and examples only, build dependencies nowhere.
    fn serves(self, optional: bool, used: Use) -> (serves: bool)
        ensures
            serves == match used {
                Use::Enable => optional && !(self is Dev),
                Use::Request => !(self is Dev),
                Use::Link { dev_only } => self is Normal || (self is Dev && dev_only),
            },
    {
        match used {
            Use::Enable => optional && !matches!(self, Self::Dev),
            Use::Request => !matches!(self, Self::Dev),
            Use::Link { dev_only } => match self {
                Self::Normal => true,
                Self::Dev => dev_only,
                Self::Build => false,
            },
        }
    }
}

} // verus!

/// A dependency to insert or update via [`upsert_dependency`].
///
/// It has one source: [`version`], `path`, or `workspace`.  The
/// combination of fields determines the rendered form: a bare version
/// string (`name = "^1"`) when only [`version`] is set, otherwise an
/// inline table (`name = { version = "^1", features = [...] }`).
///
/// [`version`]: NewDependency::version
#[derive(Debug, Clone, Default)]
pub struct NewDependency {
    /// Manifest key (the package name).
    pub name: String,
    /// Version requirement string (e.g. `^1.3.1`).  `None` for a
    /// path-only entry.
    pub version: Option<String>,
    /// Emit `path = "..."` (local path dependency).
    pub path: Option<String>,
    /// Emit `workspace = true` (the workspace's shared source).
    pub workspace: bool,
    /// Features to enable on the dependency (`features = [...]`).  An
    /// existing entry that keeps its kind of source (registry, path,
    /// workspace) keeps the features it lists and gains the ones it
    /// lacks.
    pub features: Vec<String>,
    /// `Some(false)` writes `default-features = false`.  `Some(true)`
    /// removes the key, since enabled is the default, but writes `true`
    /// with [`Self::workspace`], whose shared entry may disable them.
    /// `None` leaves an existing entry's key as it is.
    pub default_features: Option<bool>,
    /// `Some(true)` writes `optional = true`, and `Some(false)` removes
    /// the key: what enabled the dependency then no longer works, which
    /// [`remove_feature_uses`] cleans up.  `None` leaves an existing
    /// entry's key as it is.
    pub optional: Option<bool>,
}

/// Parse manifest text into an editable document.
///
/// # Errors
/// Returns [`EditError::Parse`] when `text` is not valid TOML.
pub fn parse_document(text: &str) -> Result<DocumentMut, EditError> {
    // The parser quotes the manifest.
    text.parse::<DocumentMut>()
        .map_err(|err| EditError::Parse(hide_credentials(&err.to_string())))
}

/// Insert `dep` into the chosen table, or update it in place if a key
/// of the same name already exists: the entry takes `dep`'s source and
/// the fields `dep` names, and keeps its other keys and their comments.
///
/// When the keys below the table's header are sorted, the new one goes to
/// its sorted place (matching `cargo add`), and otherwise to the end.  A
/// `[dependencies.<name>]` table does not count and keeps its place.
///
/// # Errors
/// Returns [`EditError::NotATable`] when the target table header is
/// present but does not hold a table, and
/// [`EditError::DeclaredElsewhere`] when another table of the same kind
/// has the name.  Comparing the names, places and order found there, and
/// making a missing table the way those around it are written, is about
/// the text of the `toml_edit` document, which Verus has no model of;
/// `a_dependency_with_its_own_table_does_not_hide_the_order_of_the_others`,
/// `upsert_refuses_a_name_that_a_conditional_table_declares`,
/// `an_edit_goes_to_the_table_of_its_condition` and
/// `inline_target_tables_stay_inline` cover it.
pub fn upsert_dependency(
    doc: &mut DocumentMut,
    place: impl Into<Place>,
    dep: &NewDependency,
) -> Result<(), EditError> {
    let place = place.into();
    let declared = declarations(doc)
        .into_iter()
        .find(|it| it.name == dep.name && it.place.table == place.table && it.place != place);
    if let Some(declared) = declared {
        return Err(EditError::DeclaredElsewhere {
            name: declared.name,
            place: declared.place,
            wanted: place,
        });
    }
    let keys = place.keys();
    let mut item = doc.as_item_mut();
    for (depth, key) in keys.iter().enumerate() {
        let inline = item.is_inline_table();
        let tables = item
            .as_table_like_mut()
            .ok_or_else(|| not_a_table(&keys[..depth]))?;
        item = tables.entry(key).or_insert_with(|| {
            if inline {
                return Item::Value(Value::InlineTable(toml_edit::InlineTable::new()));
            }
            // A freshly created table renders its header flush against
            // the preceding line; a blank-line prefix matches the
            // spacing cabin scaffolds and cargo emits between tables.
            let mut created = Table::new();
            created.decor_mut().set_prefix("\n");
            // `[target]` and `[target.'cfg(..)']` get no header.
            created.set_implicit(depth + 1 < keys.len());
            Item::Table(created)
        });
    }
    let tbl = item.as_table_like_mut().ok_or_else(|| not_a_table(&keys))?;

    if let Some(entry) = tbl.get_mut(&dep.name) {
        update_dependency(entry, dep);
        return Ok(());
    }
    // Every part of a dotted key such as `fmt.version` counts, because
    // `sort_values` would move those too.
    let was_sorted = tbl.get_values().iter().map(|(key, _)| key).is_sorted();
    tbl.insert(&dep.name, Item::Value(dependency_value(dep)));
    if was_sorted {
        tbl.sort_values();
    }
    // `dependencies = { ... }` on one line: even the spacing around
    // the key that arrived.
    if let Some(inline) = item.as_inline_table_mut()
        && !inline.to_string().contains('\n')
    {
        inline.fmt();
    }
    Ok(())
}

/// Remove `name` from the chosen table.
///
/// Returns `true` when an entry was removed, `false` when it was
/// absent.  If the table becomes empty, the table header itself is
/// removed too, and so is a `[target.'cfg(..)']` table that held
/// nothing else.  An empty table stays where
/// [`check_condition_order`] would otherwise fail.  All comments above a
/// removed header are gone until [`keep_separate_comments`] restores
/// those that an empty line separates from it.
///
/// Which tables are empty is read off the `toml_edit` document, which
/// Verus has no model of; `remove_last_entry_drops_empty_table`,
/// `an_edit_goes_to_the_table_of_its_condition` and
/// `an_edit_keeps_the_order_of_the_conditions` cover it.
pub fn remove_dependency(doc: &mut DocumentMut, place: impl Into<Place>, name: &str) -> bool {
    fn drop_empty(tables: &mut dyn toml_edit::TableLike, keys: &[&str]) {
        if let Some((key, below)) = keys.split_first()
            && let Some(inner) = tables.get_mut(key).and_then(Item::as_table_like_mut)
        {
            drop_empty(inner, below);
            if inner.is_empty() {
                tables.remove(key);
            }
        }
    }

    let place = place.into();
    let keys = place.keys();
    let top: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    let table = keys
        .iter()
        .try_fold(top, |tables, key| tables.get_mut(key)?.as_table_like_mut());
    if table.and_then(|table| table.remove(name)).is_none() {
        return false;
    }
    let mut pruned = doc.clone();
    drop_empty(pruned.as_table_mut(), &keys);
    if check_condition_order(&pruned).is_ok() {
        *doc = pruned;
    }
    true
}

/// Check that `doc`, once written, lists the conditions with settings in
/// the order it has had them since it was parsed.  That order decides
/// which of two settings applies, such as two `interface-defines` of one
/// macro.  It can change when the first entry of a condition is removed,
/// or when a condition gets a table before those of another.  Conditions
/// that only declare dependencies are not compared.
///
/// The order is that of the keys of a `toml_edit` document, which Verus
/// has no model of; `an_edit_keeps_the_order_of_the_conditions` covers
/// it.
///
/// # Errors
/// Returns [`EditError::ReordersConditions`] when the order differs.
pub fn check_condition_order(doc: &DocumentMut) -> Result<(), EditError> {
    let conditions = |doc: &DocumentMut| -> Vec<String> {
        let targets = doc.get("target").and_then(Item::as_table_like);
        let targets = targets.into_iter().flat_map(toml_edit::TableLike::iter);
        let dependencies = [DepTable::Normal, DepTable::Dev, DepTable::Build].map(DepTable::header);
        let has_settings = |tables: &Item| {
            tables
                .as_table_like()
                .is_some_and(|it| it.iter().any(|(key, _)| !dependencies.contains(&key)))
        };
        targets
            .filter(|(key, tables)| Condition::parse_cfg(key).is_ok() && has_settings(tables))
            .map(|(key, _)| key.to_owned())
            .collect()
    };
    if conditions(&parse_document(&doc.to_string())?) == conditions(doc) {
        Ok(())
    } else {
        Err(EditError::ReordersConditions)
    }
}

/// One entry of a dependency table.
pub struct Declaration {
    pub place: Place,
    pub name: String,
    optional: bool,
}

/// Every dependency `doc` declares.
pub fn declarations(doc: &DocumentMut) -> Vec<Declaration> {
    let mut found = Vec::new();
    let mut scan = |condition: Option<&str>, tables: &dyn toml_edit::TableLike| {
        for table in [DepTable::Normal, DepTable::Dev, DepTable::Build] {
            if let Some(entries) = tables.get(table.header()).and_then(Item::as_table_like) {
                found.extend(entries.iter().map(|(name, entry)| Declaration {
                    place: Place {
                        table,
                        condition: condition.map(str::to_owned),
                    },
                    name: name.to_owned(),
                    optional: entry.get("optional").and_then(Item::as_bool) == Some(true),
                }));
            }
        }
    };
    scan(None, doc.as_table());
    if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
        for (key, item) in targets.iter() {
            if let Some(tables) = item.as_table_like() {
                scan(Some(key), tables);
            }
        }
    }
    found
}

/// Remove what `[features]` entries and target `deps` say about the
/// dependency `name` where no declaration left in `doc` serves it.
/// Returns the lists that changed, such as `features.simd` or
/// `target.app.deps`; an emptied list stays, so the feature still exists.
///
/// In `deps`, `name` alone means this package's target of that name when
/// there is one, and `name:target` this package when it is called `name`:
/// neither is a use of the dependency.
///
/// Verus proves which declaration serves which use
/// (`DepTable::serves`).  Finding both in the document, telling a use
/// from the name of a target or of the package, and placing the comments
/// around a removed entry read `toml_edit`'s tree, which it has no model
/// of; the tests below that call this function cover them.
pub fn remove_dependency_uses(doc: &mut DocumentMut, name: &str) -> Vec<String> {
    let mut changed = remove_feature_uses(doc, name);
    let works = served_by(doc, name);
    let is_target = doc.get("target").is_some_and(|t| t.get(name).is_some());
    let package = doc.get("package").and_then(|p| p.get("name"));
    let is_package = package.and_then(Item::as_str) == Some(name);
    if let Some(targets) = doc.get_mut("target").and_then(Item::as_table_like_mut) {
        for (target, item) in targets.iter_mut() {
            let kind = item.get("type").and_then(Item::as_str);
            let dev_only = matches!(kind, Some("test" | "example"));
            let keep = |reference: &str| {
                let other = match reference.split_once(':') {
                    Some((package, _)) => package != name || is_package,
                    None => reference != name || is_target,
                };
                other || works(Use::Link { dev_only })
            };
            let list = item.as_table_like_mut().and_then(|t| t.get_mut("deps"));
            if list.is_some_and(|list| retain_named(list, &keep)) {
                changed.push(format!("target.{target}.deps"));
            }
        }
    }
    changed
}

/// The part of [`remove_dependency_uses`] about `[features]`.
pub fn remove_feature_uses(doc: &mut DocumentMut, name: &str) -> Vec<String> {
    let works = served_by(doc, name);
    let mut changed = Vec::new();
    if let Some(features) = doc.get_mut("features").and_then(Item::as_table_like_mut) {
        for (feature, list) in features.iter_mut() {
            let keep = |entry: &str| match FeatureEntry::parse(entry) {
                Ok(FeatureEntry::OptionalDep(dep)) if dep == name => works(Use::Enable),
                Ok(FeatureEntry::DepFeature { dep, .. }) if dep == name => works(Use::Request),
                _ => true,
            };
            if retain_named(list, &keep) {
                changed.push(format!("features.{feature}"));
            }
        }
    }
    changed
}

/// Finish the removals that made `doc` out of a clone of `before`: what an
/// empty line separates from a header that is gone, such as a license at
/// the top of the file, moves to the next header that is left, or to the
/// end of the file.  The comment directly above a header goes with it.
/// The position of a header identifies it, so `doc` must not have been
/// parsed anew in between.
///
/// Verus proves where the lines that go with a header start, and where the
/// removed headers in front of one that is left start (`after_last`).  It
/// has no model of the `str` methods that tell which line is empty, nor of
/// the `toml_edit` document.  Assumed is that every header of a parsed
/// document has a position of its own, that these ascend in the order of
/// the file, and that a removal changes none of them;
/// `a_removed_header_takes_only_the_comment_directly_above_it` and
/// `a_comment_apart_from_the_last_header_ends_the_file` cover it.
pub fn keep_separate_comments(mut before: DocumentMut, doc: &mut DocumentMut) {
    struct Headers<F>(F);
    impl<F: FnMut(isize, &mut Decor)> VisitMut for Headers<F> {
        fn visit_table_mut(&mut self, table: &mut Table) {
            if let Some(position) = table.position() {
                (self.0)(position, table.decor_mut());
            }
            visit_mut::visit_table_mut(self, table);
        }
    }

    fn is_empty(line: &str) -> bool {
        line.ends_with('\n') && line.trim().is_empty()
    }
    fn separate(above: &str) -> String {
        let lines: Vec<&str> = above.split_inclusive('\n').collect();
        let empty: Vec<bool> = lines.iter().map(|line| is_empty(line)).collect();
        let separate = lines[..after_last(&empty)].concat();
        if separate.trim().is_empty() {
            String::new()
        } else {
            separate
        }
    }
    // `carried` is empty, or it ends with an empty line.
    fn push(carried: &mut String, text: &str) {
        let follows = !carried.is_empty();
        let lines = text.split_inclusive('\n');
        carried.extend(lines.skip_while(|line| follows && is_empty(line)));
    }

    let mut headers = Vec::new();
    Headers(|position, decor: &mut Decor| headers.push((position, text(decor.prefix()))))
        .visit_document_mut(&mut before);
    headers.sort();
    let mut left = vec![false; headers.len()];
    let index = |position| headers.binary_search_by_key(&position, |(position, _)| *position);
    Headers(|position, _: &mut Decor| {
        if let Ok(index) = index(position) {
            left[index] = true;
        }
    })
    .visit_document_mut(doc);

    let carried_to = |index: usize| {
        let mut carried = String::new();
        for (_, above) in &headers[after_last(&left[..index])..index] {
            push(&mut carried, &separate(above));
        }
        carried
    };
    Headers(|position, decor: &mut Decor| {
        let mut above = index(position).map_or_default(carried_to);
        if !above.is_empty() {
            push(&mut above, &text(decor.prefix()));
            decor.set_prefix(above);
        }
    })
    .visit_document_mut(doc);
    let mut end = carried_to(headers.len());
    if !end.is_empty() {
        let length = end.len();
        push(&mut end, &text(Some(doc.trailing())));
        if end.len() == length {
            let comment = end.trim_end().len();
            let line_end = end[comment..].find('\n').map_or(0, |at| at + 1);
            end.truncate(comment + line_end);
        }
        doc.set_trailing(end);
    }
}

verus! {

/// The index behind the last of `marks` that is set, or 0.
fn after_last(marks: &[bool]) -> (index: usize)
    ensures
        index <= marks@.len(),
        index > 0 ==> marks@[index - 1],
        forall|at: int| index <= at < marks@.len() ==> !#[trigger] marks@[at],
{
    let mut index = marks.len();
    while index > 0 && !marks[index - 1]
        invariant
            index <= marks@.len(),
            forall|at: int| index <= at < marks@.len() ==> !#[trigger] marks@[at],
        decreases index,
    {
        index -= 1;
    }
    index
}

} // verus!

/// Whether a declaration of `name` in `doc` serves a use.
fn served_by(doc: &DocumentMut, name: &str) -> impl Fn(Use) -> bool + use<> {
    let mut declared = declarations(doc);
    declared.retain(|declaration| declaration.name == name);
    move |used| {
        declared
            .iter()
            .any(|it| it.place.table.serves(it.optional, used))
    }
}

/// Remove the entries of a list of names, or of tables with a `name`,
/// that `keep` refuses.  Returns whether there were any.
fn retain_named(list: &mut Item, keep: &dyn Fn(&str) -> bool) -> bool {
    if let Item::ArrayOfTables(tables) = list {
        let before = tables.len();
        tables.retain(|table| table.get("name").and_then(Item::as_str).is_none_or(keep));
        return tables.len() < before;
    }
    let Some(list) = list.as_array_mut() else {
        return false;
    };
    let before = list.len();
    let mut index = 0;
    while let Some(entry) = list.get(index) {
        let in_table = || entry.as_inline_table()?.get("name")?.as_str();
        if entry.as_str().or_else(in_table).is_none_or(keep) {
            index += 1;
        } else {
            remove_with_comments(list, index);
        }
    }
    list.len() < before
}

/// Remove one element, the comments above it and the one that ends its
/// line.
fn remove_with_comments(list: &mut Array, index: usize) {
    let removed = list.remove(index);
    let before = text(removed.decor().prefix());
    if let Some(next) = list.get_mut(index) {
        let decor = next.decor_mut();
        decor.set_prefix(closed_up(&before, &text(decor.prefix())));
        return;
    }
    let mut after = text(Some(list.trailing()));
    if !list.trailing_comma() {
        after.insert_str(0, &text(removed.decor().suffix()));
    }
    list.set_trailing(closed_up_at_end(&before, &after));
}

/// [`remove_with_comments`] for a field, except that the comment that
/// ends the line stays with a field in front of it on that line.
fn remove_field_with_comments(fields: &mut InlineTable, key: &str) {
    let is_first = fields.iter().next().is_some_and(|(first, _)| first == key);
    let mut keys = fields.iter().map(|(key, _)| key);
    let next = keys.position(|it| it == key).and_then(|_| keys.next());
    let next = next.map(str::to_owned);
    drop(keys);
    let Some((removed, value)) = fields.remove_entry(key) else {
        return;
    };
    let before = text(removed.leaf_decor().prefix());
    let shares_line = !is_first && !before.contains('\n');
    if let Some(mut next) = next.and_then(|next| fields.key_mut(&next)) {
        if !shares_line {
            let decor = next.leaf_decor_mut();
            decor.set_prefix(closed_up(&before, &text(decor.prefix())));
        }
        return;
    }
    let mut after = text(Some(fields.trailing()));
    if !fields.trailing_comma() {
        after.insert_str(0, &text(value.decor().suffix()));
    }
    fields.set_trailing(if shares_line {
        after
    } else {
        closed_up_at_end(&before, &after)
    });
}

fn text(raw: Option<&RawString>) -> String {
    raw.and_then(RawString::as_str).unwrap_or("").to_owned()
}

/// The text between two entries once the entry between them is removed.
/// That entry had `before` in front of it and `after` behind it.  A
/// comment after the comma that ends an entry's line stands in front of
/// the next entry: `before` starts with the previous entry's comment, and
/// `after` with the removed entry's.
fn closed_up(before: &str, after: &str) -> String {
    let previous_line = before.split_once('\n').map_or("", |(line, _)| line);
    match after.find('\n') {
        Some(end) => format!("{previous_line}{}", &after[end..]),
        None => before.to_owned(),
    }
}

/// [`closed_up`] for the last entry, with `after` up to the bracket.
fn closed_up_at_end(before: &str, after: &str) -> String {
    let previous_line = before.split_once('\n').map_or("", |(line, _)| line);
    match after.find('\n') {
        Some(end) => format!("{previous_line}{}", &after[end..]),
        None if previous_line.trim().is_empty() => after.to_owned(),
        None => format!("{previous_line}\n{after}"),
    }
}

/// The text in front of a new last entry, and the text behind it.
/// `tail` stood behind the entry that was the last, whose comment stays
/// on its line.
fn opened_up_at_end<'a>(tail: &'a str, indent: &str) -> (String, &'a str) {
    match tail.rfind('\n') {
        Some(end) => (format!("{}\n{indent}", &tail[..end]), &tail[end..]),
        None => (" ".to_owned(), tail),
    }
}

/// The indentation of the last of `prefixes`, the texts in front of the
/// entries, that starts a line: the last entry may follow another on its
/// line.
fn indent(prefixes: impl Iterator<Item = String>) -> String {
    prefixes
        .filter_map(|prefix| Some(prefix.rsplit_once('\n')?.1.to_owned()))
        .last()
        .unwrap_or_default()
}

/// Replace `{ workspace = true }` markers with workspace-resolved
/// values: field markers on `[package]` become the literal values
/// of `resolved`, and
/// dependency markers in every dependency table, conditional ones
/// included, become the workspace root's entries from `dependencies`,
/// with the requirement in the author's spelling and the shared
/// `features` and `default-features` written out.
///
/// All three marker spellings the parser accepts are rewritten: the
/// inline table (`fmt = { workspace = true }`), the dotted key
/// (`fmt.workspace = true`), and the header table
/// (`[dependencies.fmt]` with `workspace = true`).  A dependency
/// marker with sibling keys, such as `optional`, keeps its siblings:
/// `workspace = true` is swapped for `version = "<req>"` in place.
///
/// Format-preserving: the value takes the marker's place and keeps
/// the comments around it.  A header table that holds nothing but
/// the marker re-renders as `key = "value"` at the end of the
/// enclosing table's value entries, without its comments, and
/// comments inside an inline table that spans lines can be dropped.
/// The manifest in a package archive is normalized this way, so that
/// a published package is self-contained.
///
/// `resolved` must be the loader-resolved package: an
/// unresolved marker in it is an invariant violation.  It surfaces as
/// [`EditError::MissingResolvedField`], or for a standard field as a
/// failed debug assertion where those are enabled.
/// Likewise every dependency marker must have an entry with a
/// requirement in `dependencies`.
///
/// Returns `Ok(None)` when the manifest contains no markers so
/// callers can archive the on-disk bytes untouched.
///
/// # Errors
/// Returns [`EditError::Parse`] when `text` is not valid TOML,
/// [`EditError::MissingResolvedField`] when a `[package]`
/// marker has no value in `resolved`, and
/// [`EditError::MissingWorkspaceDependency`] when a dependency
/// marker has no requirement in `dependencies`.
pub fn normalize_workspace_markers(
    text: &str,
    resolved: &cabin_core::Package,
    dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<Option<String>, EditError> {
    let mut doc = parse_document(text)?;
    let package_changed = substitute_package_markers_in(&mut doc, resolved)?;
    let deps_changed = substitute_dependency_markers_in(&mut doc, dependencies)?;
    Ok((package_changed || deps_changed).then(|| doc.to_string()))
}

/// The `[package]` pass of [`normalize_workspace_markers`]: rewrite its
/// `{ workspace = true }` markers to the resolved literal values.
/// Returns whether the document changed.
///
/// Finding the markers reads the `toml_edit` document, which Verus has
/// no model of; `packaged_member_with_shared_package_fields_matches_literal_twin`
/// covers it.
fn substitute_package_markers_in(
    doc: &mut DocumentMut,
    resolved: &cabin_core::Package,
) -> Result<bool, EditError> {
    let Some(package) = doc.get_mut("package").and_then(Item::as_table_like_mut) else {
        return Ok(false);
    };
    let language = &resolved.language;
    let shared = [
        "version",
        "license",
        "description",
        "repository",
        "homepage",
        "documentation",
        "keywords",
    ]
    .map(|field| {
        let spelling = resolved.shared_spelling.get(field);
        (field, spelling.and_then(|value| value.parse().ok()))
    });
    let standards: [(&'static str, Option<Value>); 4] = [
        (
            "c-standard",
            language
                .c_standard_value()
                .map(|standard| toml_edit::Value::from(standard.as_str())),
        ),
        (
            "cxx-standard",
            language
                .cxx_standard_value()
                .map(|standard| toml_edit::Value::from(standard.as_str())),
        ),
        (
            "interface-c-standard",
            language
                .interface_c_standard_value()
                .map(|req| interface_value(req, cabin_core::CStandard::as_str)),
        ),
        (
            "interface-cxx-standard",
            language
                .interface_cxx_standard_value()
                .map(|req| interface_value(req, cabin_core::CxxStandard::as_str)),
        ),
    ];
    let mut changed = false;
    for (key, literal) in shared.into_iter().chain(standards) {
        let Some(item) = package.get(key) else {
            continue;
        };
        let is_marker = item
            .as_table_like()
            .is_some_and(|table| table.contains_key("workspace"));
        if !is_marker {
            continue;
        }
        let Some(value) = literal else {
            return Err(EditError::MissingResolvedField { field: key });
        };
        replace_marker(package, key, value);
        changed = true;
    }
    Ok(changed)
}

/// The manifest value for a resolved interface requirement:
/// `"none"`, the minimum-only string, or the bounded
/// `{ min = "...", max = "..." }` inline table.
fn interface_value<S: Copy>(
    requirement: cabin_core::InterfaceRequirement<S>,
    as_str: fn(S) -> &'static str,
) -> toml_edit::Value {
    match requirement {
        cabin_core::InterfaceRequirement::None => toml_edit::Value::from("none"),
        cabin_core::InterfaceRequirement::Requirement(requirement) => match requirement.max() {
            None => toml_edit::Value::from(as_str(requirement.min())),
            Some(max) => {
                let mut table = toml_edit::InlineTable::new();
                table.insert("min", as_str(requirement.min()).into());
                table.insert("max", as_str(max).into());
                toml_edit::Value::InlineTable(table)
            }
        },
    }
}

/// Whether a dependency entry's value is the `workspace = true`
/// opt-in marker (any of the three TOML spellings).
fn is_workspace_dep_marker(item: &Item) -> bool {
    item.as_table_like()
        .and_then(|table| table.get("workspace"))
        .and_then(Item::as_bool)
        == Some(true)
}

/// Put `value` in the place of the marker `key`, which has no other
/// keys.
///
/// Every choice here, in [`rename_workspace_to_version`] and in
/// [`substitute_markers_under`] is about `toml_edit`'s nodes and the
/// text around them, which Verus has no model of;
/// `normalize_keeps_the_place_and_comments_of_a_marker` and
/// `normalize_handles_dotted_and_header_table_dep_marker_spellings`
/// cover them.
fn replace_marker(table: &mut dyn toml_edit::TableLike, key: &str, mut value: Value) {
    let Some(item) = table.get_mut(key) else {
        return;
    };
    let Some(marker) = item.as_table() else {
        return replace(item, value);
    };
    // A header table (`[package.cxx-standard]`) has no place among the
    // values of `table`.
    if !marker.is_dotted() {
        table.remove(key);
        table.insert(key, Item::Value(value));
        return;
    }
    // In `fmt.workspace = true` the last key holds the decor of the line.
    let line = marker.key("workspace").map(|key| key.leaf_decor().clone());
    if let Some(old) = marker.get("workspace").and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(value);
    if let (Some(mut key), Some(line)) = (table.key_mut(key), line) {
        *key.leaf_decor_mut() = line;
    }
}

/// Replace `workspace = true` with `version = "<req>"` in a dotted or
/// header table, in place.
fn rename_workspace_to_version(table: &mut toml_edit::Table, requirement: &str) {
    let keys: Vec<String> = table.iter().map(|(key, _)| key.to_owned()).collect();
    // Moving every entry to the end in turn keeps their order.
    for key in keys {
        let Some((mut key, mut item)) = table.remove_entry(&key) else {
            continue;
        };
        if key.get() == "workspace" {
            key = Key::new("version")
                .with_leaf_decor(key.leaf_decor().clone())
                .with_dotted_decor(key.dotted_decor().clone());
            replace(&mut item, Value::from(requirement));
        }
        table.insert_formatted(&key, item);
    }
}

/// Replace `workspace = true` with `version = "<req>"` inside an
/// inline dependency table, preserving sibling keys, entry order and
/// the comment after the table.  The rebuilt table's keys reset to
/// default rendering (cloned values keep their own decor), so comments
/// inside a table that spans lines can be dropped.
fn swap_workspace_for_version(table: &mut toml_edit::InlineTable, requirement: &str) {
    let keys: Vec<String> = table.iter().map(|(key, _)| key.to_owned()).collect();
    let mut rebuilt = toml_edit::InlineTable::new();
    for key in keys {
        if key == "workspace" {
            rebuilt.insert("version", Value::from(requirement));
        } else if let Some(value) = table.get(&key) {
            rebuilt.insert(&key, value.clone());
        }
    }
    *rebuilt.decor_mut() = table.decor().clone();
    *table = rebuilt;
}

/// The dependency pass of [`normalize_workspace_markers`]: rewrite
/// `{ workspace = true }` dependency markers to the workspace
/// requirement strings, in the document's own dependency tables and
/// in those of each `[target.'cfg(...)']`.
/// Returns whether the document changed.
///
/// Finding those tables reads the `toml_edit` document, which Verus has
/// no model of; `packaged_member_with_workspace_dep_matches_literal_twin`
/// covers it.
fn substitute_dependency_markers_in(
    doc: &mut DocumentMut,
    dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<bool, EditError> {
    let mut changed = substitute_markers_under(doc.as_table_mut(), dependencies)?;
    // A named target has no dependency table, so nothing in one matches.
    if let Some(targets) = doc.get_mut("target").and_then(Item::as_table_like_mut) {
        for (_, target) in targets.iter_mut() {
            if let Some(target) = target.as_table_like_mut() {
                changed |= substitute_markers_under(target, dependencies)?;
            }
        }
    }
    Ok(changed)
}

/// Rewrite the markers of the dependency tables directly under
/// `parent`.  Returns whether anything changed.
fn substitute_markers_under(
    parent: &mut dyn toml_edit::TableLike,
    dependencies: &cabin_core::WorkspaceDependencies,
) -> Result<bool, EditError> {
    let mut changed = false;
    for header in ["dependencies", "build-dependencies", "dev-dependencies"] {
        let Some(table) = parent.get_mut(header).and_then(Item::as_table_like_mut) else {
            continue;
        };
        let marker_keys: Vec<String> = table
            .iter()
            .filter(|(_, item)| is_workspace_dep_marker(item))
            .map(|(key, _)| key.to_owned())
            .collect();
        for key in marker_keys {
            let shared = cabin_core::PackageName::new(key.as_str())
                .ok()
                .and_then(|name| dependencies.get(&name));
            let Some((shared, requirement)) =
                shared.and_then(|dep| Some((dep, dep.requirement.as_deref()?)))
            else {
                return Err(EditError::MissingWorkspaceDependency { name: key });
            };
            let shares_settings = !shared.features.is_empty() || !shared.default_features;
            let Some(item) = table.get_mut(&key) else {
                continue;
            };
            if !shares_settings && item.as_table_like().is_some_and(|entry| entry.len() == 1) {
                // The bare-string form an author would write.
                replace_marker(table, &key, Value::from(requirement));
            } else if let Some(inline) = item.as_inline_table_mut() {
                swap_workspace_for_version(inline, requirement);
                if shares_settings {
                    write_shared_settings(inline, shared);
                    // The last value kept the space before `}`.
                    inline.fmt();
                }
            } else if let Some(entry) = item.as_table_mut() {
                rename_workspace_to_version(entry, requirement);
                write_shared_settings(entry, shared);
            }
            changed = true;
        }
    }
    Ok(changed)
}

/// Write out in `entry` the settings it takes from `shared`.
///
/// `cabin-core` proves which settings those are, and
/// [`default_features_key`] whether one needs a key.  Writing them edits
/// `toml_edit`'s nodes, which Verus has no model of;
/// `packaged_member_writes_out_the_features_it_inherits` covers it.
fn write_shared_settings(
    entry: &mut dyn toml_edit::TableLike,
    shared: &cabin_core::WorkspaceDependency,
) {
    if !shared.features.is_empty() {
        let own: Vec<String> = entry
            .get("features")
            .and_then(Item::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect();
        let features: toml_edit::Array = shared.features_with(&own).into_iter().collect();
        set(entry, "features", Value::Array(features));
    }
    let own = entry.get("default-features").and_then(Item::as_bool);
    let enabled = shared.default_features_with(own);
    if let Some(value) = default_features_key(enabled, false) {
        set(entry, "default-features", Value::from(value));
    }
}

/// Build the rendered value (bare string or inline table) for `dep`.
/// The string is the shorter form of a table with only a `version`, so
/// the choice does not change what is declared.
///
/// It rests on the fields of a `toml_edit` table, which Verus has no
/// model of; `bare_version_when_only_version_is_set` and
/// `upserts_features_and_no_default_features` cover it.
fn dependency_value(dep: &NewDependency) -> Value {
    let mut entry = Item::Value(Value::InlineTable(InlineTable::new()));
    set_fields(&mut entry, dep);
    let entry = entry.into_value().expect("an inline table is a value");
    match (&dep.version, entry.as_inline_table()) {
        (Some(version), Some(fields)) if fields.len() == 1 => Value::from(version.as_str()),
        _ => entry,
    }
}

/// The source `doc` already gives the dependency `name`: in `place`,
/// else in another table, `[target.'cfg(..)']` ones last.  Only the
/// source fields of the result are set.
///
/// That order and what counts as a source are read off the `toml_edit`
/// document, which Verus has no model of;
/// `another_table_lends_a_dependency_its_source` and
/// `the_table_of_a_condition_gives_the_source_first` cover them.
pub fn declared_source(doc: &DocumentMut, place: &Place, name: &str) -> Option<NewDependency> {
    let own = place
        .keys()
        .into_iter()
        .try_fold(doc.as_item(), |item, key| item.get(key));
    let order = [
        place.table,
        DepTable::Normal,
        DepTable::Dev,
        DepTable::Build,
    ];
    let targets = doc.get("target").and_then(Item::as_table_like);
    let targets = targets.into_iter().flat_map(toml_edit::TableLike::iter);
    let entries = std::iter::once(doc.as_table() as &dyn toml_edit::TableLike)
        .chain(targets.filter_map(|(_, item)| item.as_table_like()))
        .flat_map(|tables| order.map(|table| tables.get(table.header())));
    std::iter::once(own)
        .chain(entries)
        .filter_map(|entries| entries?.as_table_like()?.get(name))
        .map(|entry| {
            let field = |key| entry.get(key).and_then(Item::as_str).map(str::to_owned);
            NewDependency {
                name: name.to_owned(),
                version: entry
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| field("version")),
                path: field("path"),
                workspace: entry.get("workspace").and_then(Item::as_bool) == Some(true),
                ..NewDependency::default()
            }
        })
        .find(|dep| dep.version.is_some() || dep.path.is_some() || dep.workspace)
}

/// Update an existing entry.  `dep` has no field for some of an
/// entry's keys, such as `targets`, so an entry rebuilt from it alone
/// would silently lose them.
fn update_dependency(entry: &mut Item, dep: &NewDependency) {
    if entry.is_table_like() {
        set_fields(entry, dep);
        // A one-line inline table holds no comments, so this only
        // evens the spacing around a key that arrived or left.
        if let Some(inline) = entry.as_inline_table_mut()
            && !spans_lines(inline)
        {
            inline.fmt();
        }
    } else {
        // A bare requirement has no other keys.
        replace(entry, dependency_value(dep));
    }
}

/// Whether `table` can hold comments and has a layout to keep.
fn spans_lines(table: &InlineTable) -> bool {
    table.to_string().contains('\n')
}

/// Give the table `entry` the one source `dep` names and the fields it
/// sets.
///
/// [`same_kind`] decides whether the features merge.  Reading its inputs
/// from the `toml_edit` table is outside Verus's model and covered by
/// `another_kind_of_source_takes_the_named_features_alone`; writing
/// `optional` is too, and `add_sets_and_clears_optional` covers it.
fn set_fields(entry: &mut Item, dep: &NewDependency) {
    let inherited = entry.get("workspace").and_then(Item::as_bool) == Some(true);
    let same_kind = same_kind(
        (inherited, entry.get("path").is_some()),
        (dep.workspace, dep.path.is_some()),
    );
    let mut sources = [
        ("path", dep.path.as_deref().map(Value::from)),
        ("version", dep.version.as_deref().map(Value::from)),
        ("workspace", dep.workspace.then(|| Value::from(true))),
    ];
    // The new source comes first: an entry that is empty in between has no
    // layout to follow.
    sources.sort_by_key(|(_, source)| source.is_none());
    for (key, source) in sources {
        set_field(entry, key, source);
    }
    if !dep.features.is_empty() {
        // Another kind of source may offer other features, so an entry
        // that changes kind takes the new list alone.
        match entry.get_mut("features").and_then(Item::as_array_mut) {
            Some(listed) if same_kind => add_names(listed, &dep.features),
            _ => {
                let mut features = Array::new();
                add_names(&mut features, &dep.features);
                set_field(entry, "features", Some(Value::Array(features)));
            }
        }
    }
    if let Some(enabled) = dep.default_features {
        let value = default_features_key(enabled, dep.workspace);
        set_field(entry, "default-features", value.map(Value::from));
    }
    if let Some(optional) = dep.optional {
        set_field(entry, "optional", optional.then(|| Value::from(true)));
    }
}

verus! {

/// What a flag and its `--no-` counterpart, at most one of them given,
/// ask of a field of [`NewDependency`]; `None` leaves it alone.
#[must_use]
pub fn switched(on: bool, off: bool) -> (switched: Option<bool>)
    ensures
        !on && !off ==> switched is None,
        on && !off ==> switched == Some(true),
        off && !on ==> switched == Some(false),
{
    if off {
        Some(false)
    } else if on {
        Some(true)
    } else {
        None
    }
}

/// The `default-features` key that makes an entry's setting `enabled`.
/// No key means on, except where the entry is `inherited`: there it
/// means what the shared entry says.
fn default_features_key(enabled: bool, inherited: bool) -> (key: Option<bool>)
    ensures
        key matches Some(value) ==> value == enabled,
        key is None <==> enabled && !inherited,
{
    if enabled && !inherited {
        None
    } else {
        Some(enabled)
    }
}

/// Whether an entry keeps its kind of source.  Each side is whether it
/// is inherited from the workspace, and whether it is a path; neither
/// means a registry version.
fn same_kind(had: (bool, bool), has: (bool, bool)) -> (same: bool)
    ensures
        same == (had == has),
{
    had.0 == has.0 && had.1 == has.1
}

} // verus!

/// Append to `list` the names of `wanted` it lacks, each on a line of
/// its own when the list's last name ends its line.
///
/// [`merge_names`] decides the names.  Verus has no model of `toml_edit`'s
/// arrays and the text around their values, so where the names go is
/// covered by `updating_an_entry_adds_the_features_it_lacks`.
fn add_names(list: &mut Array, wanted: &[String]) {
    let mut names: Vec<String> = list
        .iter()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    let listed = names.len();
    merge_names(&mut names, wanted);
    let indent = indent(list.iter().map(|name| text(name.decor().prefix())));
    for name in &names[listed..] {
        let mut value = Value::from(name.as_str());
        if let Some(last) = list.len().checked_sub(1) {
            // What follows the last name belongs to the list after a
            // trailing comma, and to that name without one.  The name's
            // own comment stays on its line.
            let comma = list.trailing_comma();
            let decor = list.get(last).expect("the index is the last one").decor();
            let tail = text(if comma {
                Some(list.trailing())
            } else {
                decor.suffix()
            });
            let (prefix, tail) = opened_up_at_end(&tail, &indent);
            value.decor_mut().set_prefix(prefix);
            if comma {
                list.set_trailing(tail);
            } else {
                value.decor_mut().set_suffix(tail);
                let name = list.get_mut(last).expect("the index is the last one");
                name.decor_mut().set_suffix("");
            }
        }
        list.push_formatted(value);
    }
}

/// Give the field `key` of the table `entry` the value `value`, or
/// remove it.  The comments on the other fields stay with them.
///
/// Verus has no model of `toml_edit`'s tables and the text around their
/// values; `updating_an_entry_that_spans_lines_keeps_the_comments_of_the_rest`
/// covers it.
fn set_field(entry: &mut Item, key: &str, value: Option<Value>) {
    let has_key = entry.get(key).is_some();
    if let Some(inline) = entry.as_inline_table_mut()
        && spans_lines(inline)
    {
        match value {
            None => return remove_field_with_comments(inline, key),
            Some(value) if !has_key => return append_field(inline, key, value),
            Some(_) => {}
        }
    }
    let Some(fields) = entry.as_table_like_mut() else {
        return;
    };
    match value {
        Some(value) => set(fields, key, value),
        None => drop(fields.remove(key)),
    }
}

/// Append a field, on a line of its own when the last one ends its line.
fn append_field(fields: &mut InlineTable, key: &str, mut value: Value) {
    let keys = fields.iter().filter_map(|(key, _)| fields.key(key));
    let indent = indent(keys.map(|key| text(key.leaf_decor().prefix())));
    let mut tail = text(Some(fields.trailing()));
    if !fields.trailing_comma()
        && let Some((_, last)) = fields.iter_mut().last()
    {
        tail.insert_str(0, &text(last.decor().suffix()));
        last.decor_mut().set_suffix("");
    }
    let (prefix, tail) = opened_up_at_end(&tail, &indent);
    fields.set_trailing(tail);
    *value.decor_mut() = Decor::new(" ", "");
    let key = Key::new(key).with_leaf_decor(Decor::new(prefix, " "));
    fields.insert_formatted(&key, value);
}

fn set(fields: &mut dyn toml_edit::TableLike, key: &str, value: Value) {
    match fields.get_mut(key) {
        Some(item) => replace(item, value),
        None => drop(fields.insert(key, Item::Value(value))),
    }
}

/// Replace `item`'s value, keeping the comments around it.
fn replace(item: &mut Item, mut value: Value) {
    if let Some(old) = item.as_value() {
        *value.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    const PACKAGE_ONLY: &str = r#"[package]
name = "demo"
version = "0.1.0"
"#;

    fn registry_dep(name: &str, version: &str) -> NewDependency {
        NewDependency {
            name: name.to_owned(),
            version: Some(version.to_owned()),
            ..NewDependency::default()
        }
    }

    #[test]
    fn upserts_path_dependency_without_version() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        let dep = NewDependency {
            name: "mylib".to_owned(),
            path: Some("../mylib".to_owned()),
            ..NewDependency::default()
        };
        upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
        let out = doc.to_string();
        assert!(
            out.contains("mylib = { path = \"../mylib\" }"),
            "got:\n{out}"
        );
    }

    #[test]
    fn upserts_features_and_no_default_features() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        let dep = NewDependency {
            name: "fmt".to_owned(),
            version: Some("^10".to_owned()),
            features: vec!["a".to_owned(), "b".to_owned(), "a".to_owned()],
            default_features: Some(false),
            ..NewDependency::default()
        };
        upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
        let out = doc.to_string();
        assert!(
            out.contains(
                "fmt = { version = \"^10\", features = [\"a\", \"b\"], default-features = false }"
            ),
            "got:\n{out}"
        );
    }

    /// A scoped name is not a legal bare TOML key; `toml_edit` must
    /// quote it on insert and the result must parse back to the same
    /// dependency key.
    #[test]
    fn upserts_scoped_dependency_with_quoted_key() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        let dep = NewDependency {
            name: "fmtlib/fmt".to_owned(),
            version: Some("^10".to_owned()),
            ..NewDependency::default()
        };
        upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
        let out = doc.to_string();
        assert!(
            out.contains("\"fmtlib/fmt\" = \"^10\""),
            "scoped key must be quoted, got:\n{out}"
        );
        let package = crate::parse_manifest_str(&out).unwrap().package.unwrap();
        assert_eq!(package.dependencies[0].name.as_str(), "fmtlib/fmt");
    }

    #[test]
    fn bare_version_when_only_version_is_set() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        let dep = NewDependency {
            name: "foo".to_owned(),
            version: Some("^1".to_owned()),
            ..NewDependency::default()
        };
        upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
        assert!(doc.to_string().contains("foo = \"^1\""), "got:\n{doc}");
    }

    #[test]
    fn keeps_sorted_table_sorted() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
alpha = "^1"
charlie = "^3"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("bravo", "^2")).unwrap();
        let out = doc.to_string();
        let a = out.find("alpha").unwrap();
        let b = out.find("bravo").unwrap();
        let c = out.find("charlie").unwrap();
        assert!(
            a < b && b < c,
            "expected alpha < bravo < charlie, got:\n{out}"
        );
    }

    #[test]
    fn a_dependency_with_its_own_table_does_not_hide_the_order_of_the_others() {
        for (before, after) in [
            (
                r#"[dependencies]
alpha = "^1"
charlie.version = "^3"

[dependencies.bar]
version = "^4"
"#,
                r#"[dependencies]
alpha = "^1"
bravo = "^2"
charlie.version = "^3"

[dependencies.bar]
version = "^4"
"#,
            ),
            // Sorting would also move `features`.
            (
                r#"[dependencies]
# Waits for the next release.
alpha.version = "^1"
alpha.features = ["x"]
charlie = "^3"

[dependencies.bar]
version = "^4"
"#,
                r#"[dependencies]
# Waits for the next release.
alpha.version = "^1"
alpha.features = ["x"]
charlie = "^3"
bravo = "^2"

[dependencies.bar]
version = "^4"
"#,
            ),
        ] {
            let mut doc = parse_document(before).unwrap();
            upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("bravo", "^2")).unwrap();
            assert_eq!(doc.to_string(), after);
        }
    }

    #[test]
    fn appends_to_unsorted_table() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
charlie = "^3"
alpha = "^1"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("bravo", "^2")).unwrap();
        let out = doc.to_string();
        let c = out.find("charlie").unwrap();
        let a = out.find("alpha").unwrap();
        let b = out.find("bravo").unwrap();
        assert!(
            c < a && a < b,
            "expected charlie < alpha < bravo, got:\n{out}"
        );
    }

    #[test]
    fn updates_existing_entry_in_place() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
zlib = "^1.0"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("zlib", "^2.0")).unwrap();
        let out = doc.to_string();
        assert!(out.contains("zlib = \"^2.0\""), "got:\n{out}");
        assert!(
            !out.contains("^1.0"),
            "old version should be gone, got:\n{out}"
        );
        assert_eq!(
            out.matches("zlib").count(),
            1,
            "exactly one zlib entry, got:\n{out}"
        );
    }

    #[test]
    fn updating_an_entry_keeps_its_other_keys_and_comments() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
# pinned until the upstream fix
fmt = {{ version = "^10", features = ["compiled"], optional = true }} # stays optional
png = {{
  version = "^1",
  optional = true, # only the viewer needs it
}}
zlib = "^1" # the system copy is too old
"#
        );
        let mut doc = parse_document(&src).unwrap();
        for (name, version) in [("fmt", "^11"), ("png", "^2"), ("zlib", "^2")] {
            upsert_dependency(&mut doc, DepTable::Normal, &registry_dep(name, version)).unwrap();
        }
        assert_eq!(
            doc.to_string(),
            format!(
                r#"{PACKAGE_ONLY}
[dependencies]
# pinned until the upstream fix
fmt = {{ version = "^11", features = ["compiled"], optional = true }} # stays optional
png = {{
  version = "^2",
  optional = true, # only the viewer needs it
}}
zlib = "^2" # the system copy is too old
"#
            )
        );
    }

    #[test]
    fn another_table_lends_a_dependency_its_source() {
        let doc = parse_document(
            r#"[target.'cfg(windows)'.dependencies]
a = "5"
only-here = "5"

[dependencies]
a = { version = "1", features = ["f"], optional = true }
b = { path = "../b" }
d = { version = "4", features = ["f"], default-features = false, optional = true }
no-source = { features = ["f"] }

[dev-dependencies]
a = "2"
c = { workspace = true, features = ["f"] }

[build-dependencies]
a = "3"
b = "3"
"#,
        )
        .unwrap();
        for (name, table, source) in [
            ("a", DepTable::Normal, Some("version 1")),
            ("a", DepTable::Dev, Some("version 2")),
            ("a", DepTable::Build, Some("version 3")),
            ("b", DepTable::Dev, Some("path ../b")),
            ("c", DepTable::Normal, Some("workspace")),
            ("d", DepTable::Dev, Some("version 4")),
            ("only-here", DepTable::Build, Some("version 5")),
            ("no-source", DepTable::Normal, None),
            ("none", DepTable::Normal, None),
        ] {
            let found = declared_source(&doc, &table.into(), name).map(|dep| {
                assert!(dep.features.is_empty(), "{dep:?}");
                assert_eq!((dep.default_features, dep.optional), (None, None));
                match (dep.version, dep.path, dep.workspace) {
                    (Some(req), None, false) => format!("version {req}"),
                    (None, Some(path), false) => format!("path {path}"),
                    (None, None, true) => "workspace".to_owned(),
                    other => panic!("{other:?}"),
                }
            });
            assert_eq!(found.as_deref(), source, "{name} for {table:?}");
        }
    }

    #[test]
    fn another_kind_of_source_takes_the_named_features_alone() {
        for (old, path, new) in [
            (
                "workspace = true",
                None,
                r#"features = ["b"], version = "^2""#,
            ),
            (
                r#"version = "^1""#,
                Some("../fmt"),
                r#"features = ["b"], path = "../fmt""#,
            ),
            (
                r#"path = "../fmt""#,
                None,
                r#"features = ["b"], version = "^2""#,
            ),
        ] {
            let mut doc = parse_document(&format!(
                r#"dependencies = {{ fmt = {{ {old}, features = ["a"] }} }}"#
            ))
            .unwrap();
            let dep = NewDependency {
                version: path.is_none().then(|| "^2".to_owned()),
                path: path.map(str::to_owned),
                features: vec!["b".to_owned()],
                ..registry_dep("fmt", "")
            };
            upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
            assert_eq!(
                doc.to_string(),
                format!("dependencies = {{ fmt = {{ {new} }} }}\n"),
                "from {old}"
            );
        }
    }

    #[test]
    fn updating_an_entry_adds_the_features_it_lacks() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
asio = {{ version = "^1", features = ["ssl", "coroutines"] }} # one line
fmt = {{ path = "../fmt", features = [
  "compiled", # not header-only
  "locale" # for dates
] }}
png = {{ version = "^1", features = [
  # only the exporter needs both
  "read", "write", # since 1.2
] }}
zlib.version = "^1"
zlib.features = ["a"]

[dependencies.curl]
version = "^8"
features = []
"#
        );
        let expected = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
asio = {{ version = "^2", features = ["ssl", "coroutines", "b"] }} # one line
fmt = {{ path = "../fmt-next", features = [
  "compiled", # not header-only
  "locale", # for dates
  "b"
] }}
png = {{ version = "^2", features = [
  # only the exporter needs both
  "read", "write", # since 1.2
  "b",
] }}
zlib.version = "^2"
zlib.features = ["a", "b"]

[dependencies.curl]
version = "^2"
features = ["b"]
"#
        );
        let features = || vec!["b".to_owned(), "b".to_owned()];
        let mut doc = parse_document(&src).unwrap();
        // The second round names nothing the entries lack.
        for _ in 0..2 {
            for name in ["asio", "png", "zlib", "curl"] {
                let dep = NewDependency {
                    features: features(),
                    ..registry_dep(name, "^2")
                };
                upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
            }
            let fmt = NewDependency {
                name: "fmt".to_owned(),
                path: Some("../fmt-next".to_owned()),
                features: features(),
                ..NewDependency::default()
            };
            upsert_dependency(&mut doc, DepTable::Normal, &fmt).unwrap();
            assert_eq!(doc.to_string(), expected);
        }
    }

    #[test]
    fn a_new_feature_stands_under_the_last_one() {
        for (listed, expected) in [
            ("[\n\t\"a\",\n]", "[\n\t\"a\",\n\t\"b\",\n]"),
            (
                "[\n      \"a\",\n  \"c\",\n]",
                "[\n      \"a\",\n  \"c\",\n  \"b\",\n]",
            ),
        ] {
            let entry = |list: &str| {
                format!("dependencies.a.version = \"1\"\ndependencies.a.features = {list}\n")
            };
            let mut doc = parse_document(&entry(listed)).unwrap();
            let dep = NewDependency {
                features: vec!["b".to_owned()],
                ..registry_dep("a", "1")
            };
            upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
            assert_eq!(doc.to_string(), entry(expected));
        }
    }

    #[test]
    fn updating_an_entry_that_spans_lines_keeps_the_comments_of_the_rest() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
first = {{
  # the oldest that works
  version = "^1", # raise with care
  default-features = false, # heavy
  # above the last
  ignore-interface-standard = true, # old headers
}}
last = {{
  version = "^1", # raise with care
  default-features = false # heavy
}}
new = {{
  version = "^1", # raise with care
  optional = true # only the viewer needs it
}}
shared = {{
  version = "^1", default-features = false, # both of them
  optional = true, # only the viewer needs it
}}
shared-last = {{
  version = "^1", default-features = false # both of them
}}
source = {{
  path = "../source", # the local copy
  optional = true, # only the viewer needs it
}}
source-alone = {{
  path = "../source-alone", # the local copy
}}
"#
        );
        let mut doc = parse_document(&src).unwrap();
        for (name, default_features) in [
            ("first", Some(true)),
            ("last", Some(true)),
            ("new", Some(false)),
            ("shared", Some(true)),
            ("shared-last", Some(true)),
            ("source", None),
            ("source-alone", None),
        ] {
            let dep = NewDependency {
                default_features,
                ..registry_dep(name, "^1")
            };
            upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap();
        }
        assert_eq!(
            doc.to_string(),
            format!(
                r#"{PACKAGE_ONLY}
[dependencies]
first = {{
  # the oldest that works
  version = "^1", # raise with care
  # above the last
  ignore-interface-standard = true, # old headers
}}
last = {{
  version = "^1" # raise with care
}}
new = {{
  version = "^1", # raise with care
  optional = true, # only the viewer needs it
  default-features = false
}}
shared = {{
  version = "^1", # both of them
  optional = true, # only the viewer needs it
}}
shared-last = {{
  version = "^1" # both of them
}}
source = {{
  optional = true, # only the viewer needs it
  version = "^1",
}}
source-alone = {{
  version = "^1",
}}
"#
            )
        );
    }

    #[test]
    fn updating_an_entry_replaces_its_source_and_the_named_fields() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
fmt = {{ workspace = true, features = ["compiled"], optional = true }}

[dependencies.zlib]
# the system copy is too old
version = "^1" # raise with care
ignore-interface-standard = true
"#
        );
        let mut doc = parse_document(&src).unwrap();
        let fmt = NewDependency {
            name: "fmt".to_owned(),
            path: Some("../fmt".to_owned()),
            features: vec!["header-only".to_owned()],
            ..NewDependency::default()
        };
        upsert_dependency(&mut doc, DepTable::Normal, &fmt).unwrap();
        let zlib = NewDependency {
            default_features: Some(false),
            ..registry_dep("zlib", "^2")
        };
        upsert_dependency(&mut doc, DepTable::Normal, &zlib).unwrap();
        assert_eq!(
            doc.to_string(),
            format!(
                r#"{PACKAGE_ONLY}
[dependencies]
fmt = {{ features = ["header-only"], optional = true, path = "../fmt" }}

[dependencies.zlib]
# the system copy is too old
version = "^2" # raise with care
ignore-interface-standard = true
default-features = false
"#
            )
        );
    }

    #[test]
    fn preserves_surrounding_comments() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
# keep me
alpha = "^1"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("bravo", "^2")).unwrap();
        assert!(doc.to_string().contains("# keep me"), "got:\n{doc}");
    }

    #[test]
    fn inserts_into_dev_dependencies() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        upsert_dependency(&mut doc, DepTable::Dev, &registry_dep("gtest", "^1.14")).unwrap();
        assert!(
            doc.to_string().contains("[dev-dependencies]"),
            "got:\n{doc}"
        );
    }

    #[test]
    fn remove_existing_returns_true() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
zlib = "^1"
fmt = "^10"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        assert!(remove_dependency(&mut doc, DepTable::Normal, "zlib"));
        let out = doc.to_string();
        assert!(!out.contains("zlib"), "got:\n{out}");
        assert!(out.contains("fmt"), "got:\n{out}");
    }

    #[test]
    fn remove_missing_returns_false() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
fmt = "^10"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        assert!(!remove_dependency(&mut doc, DepTable::Normal, "zlib"));
    }

    #[test]
    fn remove_last_entry_drops_empty_table() {
        let src = format!(
            r#"{PACKAGE_ONLY}
[dependencies]
zlib = "^1"
"#
        );
        let mut doc = parse_document(&src).unwrap();
        assert!(remove_dependency(&mut doc, DepTable::Normal, "zlib"));
        assert!(
            !doc.to_string().contains("[dependencies]"),
            "empty table should be removed, got:\n{doc}"
        );
    }

    fn assert_without_zlib(before: &str, after: &str) {
        let condition = r#"cfg(os = "linux")"#;
        let place = Place {
            table: DepTable::Normal,
            condition: before.contains(condition).then(|| condition.to_owned()),
        };
        let mut doc = parse_document(before).unwrap();
        assert!(remove_dependency(&mut doc, place, "zlib"));
        remove_dependency_uses(&mut doc, "zlib");
        keep_separate_comments(parse_document(before).unwrap(), &mut doc);
        assert_eq!(doc.to_string(), after, "{before}");
    }

    #[test]
    fn a_removed_header_takes_only_the_comment_directly_above_it() {
        for (before, after) in [
            // The first table of the file, without and with a comment of its own.
            (
                r#"# License

[dependencies]
zlib = "^1"

[package]
name = "demo"
"#,
                r#"# License

[package]
name = "demo"
"#,
            ),
            (
                r#"# Libraries
  [dependencies]
  zlib = "^1"
[package]
name = "demo"
"#,
                r#"[package]
name = "demo"
"#,
            ),
            // The header of an entry.
            (
                r#"# License

[dependencies.zlib]
version = "^1"

[package]
name = "demo"
"#,
                r#"# License

[package]
name = "demo"
"#,
            ),
            // One in the middle, with a use behind it that goes too.
            (
                r#"[target.demo]
type = "executable"

# Section

# Libraries
[dependencies]
zlib = "^1"
# End

# Compression

# Used for logs
[[target.demo.deps]]
name = "zlib"

# Text
[[target.demo.deps]]
name = "fmt"

[features]
"#,
                r#"[target.demo]
type = "executable"

# Section

# End

# Compression

# Text
[[target.demo.deps]]
name = "fmt"

[features]
"#,
            ),
            // Two headers at once.
            (
                r#"[package]
name = "demo"

# Platforms

[target.'cfg(os = "linux")']

# Linux

# Libraries
[target.'cfg(os = "linux")'.dependencies]
zlib = "^1"

[features]
"#,
                r#"[package]
name = "demo"

# Platforms

# Linux

[features]
"#,
            ),
        ] {
            assert_without_zlib(before, after);
            assert_without_zlib(&before.replace('\n', "\r\n"), after);
            let spaces = |text: &str| text.replace("\n\n", "\n \t\n");
            assert_without_zlib(&spaces(before), &spaces(after));
        }
    }

    #[test]
    fn a_comment_apart_from_the_last_header_ends_the_file() {
        for (before, after) in [
            (
                r#"[package]
name = "demo"

[dependencies]
zlib = "^1"
"#,
                r#"[package]
name = "demo"
"#,
            ),
            (
                r#"[package]
name = "demo"

# Section

# Libraries
[dependencies]
zlib = "^1"
"#,
                r#"[package]
name = "demo"

# Section
"#,
            ),
            (
                r#"[package]
name = "demo"

# Section

[dependencies]
zlib = "^1"

# End

"#,
                r#"[package]
name = "demo"

# Section

# End

"#,
            ),
        ] {
            assert_without_zlib(before, after);
            assert_without_zlib(&before.replace('\n', "\r\n"), after);
            let spaces = |text: &str| text.replace("\n\n", "\n \t\n");
            assert_without_zlib(&spaces(before), &spaces(after));
        }
    }

    #[test]
    fn an_inline_dependencies_table_is_edited_like_a_headed_one() {
        let mut doc = parse_document(
            r#"dependencies = { fmt = "^10" }

[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("asio", "^1")).unwrap();
        upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("fmt", "^11")).unwrap();
        assert_eq!(
            doc.to_string(),
            r#"dependencies = { asio = "^1", fmt = "^11" }

[package]
name = "demo"
version = "0.1.0"
"#
        );
        assert!(remove_dependency(&mut doc, DepTable::Normal, "fmt"));
        assert!(remove_dependency(&mut doc, DepTable::Normal, "asio"));
        assert_eq!(
            doc.to_string(),
            r#"
[package]
name = "demo"
version = "0.1.0"
"#
        );
    }

    #[test]
    fn remove_missing_table_returns_false() {
        let mut doc = parse_document(PACKAGE_ONLY).unwrap();
        assert!(!remove_dependency(&mut doc, DepTable::Dev, "anything"));
    }

    #[test]
    fn upsert_errors_when_table_key_is_not_a_table() {
        let mut doc = parse_document(
            r#"dependencies = 5
[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
        let err =
            upsert_dependency(&mut doc, DepTable::Normal, &registry_dep("zlib", "^1")).unwrap_err();
        assert_matches!(
            err,
            EditError::NotATable {
                ref table
            } if table == "dependencies",
            "expected NotATable, got {err:?}"
        );
    }

    #[test]
    fn an_edit_names_the_key_that_is_no_table() {
        let linux = r#"cfg(os = "linux")"#;
        for (text, named) in [
            ("target = 5", "target"),
            (
                r#"target.'cfg(os = "linux")' = 5"#,
                "target.cfg(os = linux)",
            ),
            (
                r#"target.'cfg(os = "linux")'.dependencies = 5"#,
                "target.cfg(os = linux).dependencies",
            ),
        ] {
            let mut doc = parse_document(text).unwrap();
            let place = Place::on_platform(DepTable::Normal, linux, &doc).unwrap();
            let error = upsert_dependency(&mut doc, place, &registry_dep("zlib", "^1"));
            let Err(EditError::NotATable { table }) = error else {
                panic!("{text}: {error:?}");
            };
            // However the key is quoted.
            assert_eq!(table.replace(['\'', '"', '\\'], ""), named);
            let condition = table.replace('\\', "").contains(r#"os = "linux""#);
            assert_eq!(condition, named.contains("linux"), "{table}");
        }
    }

    #[test]
    fn a_syntax_error_shows_no_credentials() {
        let text = r#"[package]
repository = "https://mallory:secret@example.com/app" x
"#;
        let err = parse_document(text).unwrap_err();
        assert_matches!(err, EditError::Parse(_));
        let shown = err.to_string();
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("mallory"), "{shown}");
    }

    /// The parser refuses a second declaration of one kind, whatever its
    /// condition, so writing one would leave a manifest nothing loads.
    #[test]
    fn upsert_refuses_a_name_that_a_conditional_table_declares() {
        for text in [
            r#"[target.'cfg(windows)'.dependencies]
"example/a" = "1"
"#,
            r#"[target.'cfg(windows)']
dependencies = { "example/a" = "1" }
"#,
        ] {
            let mut doc = parse_document(text).unwrap();
            let dep = registry_dep("example/a", "^2");
            let err = upsert_dependency(&mut doc, DepTable::Normal, &dep).unwrap_err();
            assert_eq!(
                err.to_string(),
                "`example/a` is already declared in `[target.'cfg(windows)'.dependencies]`, and \
                 `[dependencies]` cannot declare it again; edit that entry"
            );
            assert_eq!(doc.to_string(), text);

            // Each kind of dependency declares it on its own.
            upsert_dependency(&mut doc, DepTable::Dev, &dep).unwrap();
            assert!(doc.to_string().contains("[dev-dependencies]"));
        }
    }

    #[test]
    fn an_edit_goes_to_the_table_of_its_condition() {
        const LINUX: &str = r#"cfg(os = "linux")"#;
        let place = |table, condition: &str, doc: &DocumentMut| {
            Place::on_platform(table, condition, doc).unwrap()
        };
        let start = r#"[package]
name = "demo"

[target.demo]
type = "executable"

[features]
"#;
        let mut doc = parse_document(start).unwrap();
        let linux = place(DepTable::Normal, LINUX, &doc);
        upsert_dependency(&mut doc, linux, &registry_dep("example/a", "^1")).unwrap();
        // However it is spelled, a condition has one table.
        let linux = place(DepTable::Normal, " cfg( os=\"linux\" )", &doc);
        upsert_dependency(&mut doc, linux.clone(), &registry_dep("example/b", "^1")).unwrap();
        let added = r#"[package]
name = "demo"

[target.demo]
type = "executable"

[target.'cfg(os = "linux")'.dependencies]
"example/a" = "^1"
"example/b" = "^1"

[features]
"#;
        assert_eq!(doc.to_string(), added);

        // Nor can another table of the kind declare the name.
        let dep = registry_dep("example/a", "^2");
        let windows = place(DepTable::Normal, r#"cfg(os = "windows")"#, &doc);
        for other in [windows.clone(), DepTable::Normal.into()] {
            assert_matches!(
                upsert_dependency(&mut doc, other, &dep),
                Err(EditError::DeclaredElsewhere { place, .. }) if place == linux
            );
        }
        assert_eq!(doc.to_string(), added);

        assert!(!remove_dependency(&mut doc, windows, "example/a"));
        assert!(remove_dependency(&mut doc, linux.clone(), "example/a"));
        assert!(remove_dependency(&mut doc, linux, "example/b"));
        assert_eq!(doc.to_string(), start);

        // A manifest may spell it in several ways; each reaches its table.
        let thrice = format!(
            "[target.'{LINUX}'.profile]\n[target.'cfg(os=\"linux\")'.dependencies]\n[target.' {LINUX}'.profile]\n"
        );
        let doc = parse_document(&thrice).unwrap();
        for (spelling, key) in [
            (LINUX, LINUX),
            (r#" cfg(os = "linux")"#, r#" cfg(os = "linux")"#),
            (r#"cfg(os="linux")"#, r#"cfg(os="linux")"#),
            (r#"cfg( os = "linux" )"#, LINUX),
        ] {
            let place = place(DepTable::Normal, spelling, &doc);
            assert_eq!(place.condition.as_deref(), Some(key));
        }
        // A new table gets no spaces around its condition.
        let new = place(DepTable::Normal, r#" cfg(os = "macos") "#, &doc);
        assert_eq!(new.condition.as_deref(), Some(r#"cfg(os = "macos")"#));

        for refused in [
            "linux",
            "cfg(linux",
            // The manifest would take it for the name of a target.
            r#"cfg (os = "linux")"#,
            r#"cfg(feature = "x")"#,
            r#"cfg(cxx = "gcc")"#,
        ] {
            assert!(Place::on_platform(DepTable::Normal, refused, &doc).is_err());
        }
    }

    /// The last condition has no header of its own, so a table that it
    /// gets is written before the second table of the first.
    const UNIX_LAST: &str = r#"[target.'cfg(arch = "x86_64")'.profile]
defines = ["LEVEL=1"]

[target.'cfg(os = "linux")'.profile]
defines = ["LEVEL=2"]

[target.'cfg(arch = "x86_64")']
dev-dependencies = {}

[target]
'cfg(family = "unix")'.profile.defines = ["LEVEL=3"]
"#;

    #[test]
    fn an_edit_keeps_the_order_of_the_conditions() {
        const UNIX: &str = r#"
[target.'cfg(family = "unix")'.interface-defines]
lib = ["LEVEL=2"]
"#;
        const LINUX: &str = r#"
[target.'cfg(os = "linux")'.interface-defines]
lib = ["LEVEL=1"]
"#;
        const LIB: &str = r#"
[target.lib]
type = "header-only"
"#;
        const TABLE: &str = r#"[target.'cfg(os = "linux")'.dependencies]
"example/a" = "^1"
"#;
        const EMPTY: &str = r#"[target.'cfg(os = "linux")'.dependencies]
"#;
        const HEADED: &str = r#"[target.'cfg(os = "linux")'.dependencies."example/a"]
version = "^1"
"#;
        const DOTTED: &str = r#"[target]
'cfg(os = "linux")'.dependencies."example/a" = "^1"
"#;
        const HEADED_B: &str = r#"
[target.'cfg(os = "linux")'.dependencies."example/b"]
version = "^1"
"#;
        const UNIX_C: &str = r#"
[target.'cfg(family = "unix")'.dependencies]
"example/c" = "^1"
"#;
        let remove = |text: &str| {
            let mut doc = parse_document(text).unwrap();
            let linux = Place::on_platform(DepTable::Normal, r#"cfg(os = "linux")"#, &doc).unwrap();
            assert!(remove_dependency(&mut doc, linux, "example/a"));
            check_condition_order(&doc).map(|()| doc.to_string())
        };
        // The name of a target is no condition.
        assert_eq!(
            remove(&format!("{TABLE}{LIB}{LINUX}")).unwrap(),
            format!("{LIB}{LINUX}")
        );
        assert_eq!(
            remove(&format!("{TABLE}{UNIX}{LINUX}")).unwrap(),
            format!("{EMPTY}{UNIX}{LINUX}")
        );
        for text in [
            format!("{HEADED}{UNIX}{LINUX}"),
            format!("{HEADED}{UNIX}{HEADED_B}{LINUX}"),
            format!("{DOTTED}{UNIX}{LINUX}"),
        ] {
            assert_matches!(remove(&text), Err(EditError::ReordersConditions), "{text}");
        }
        // The order means nothing among dependencies.
        for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
            let rest = format!("{UNIX_C}{HEADED_B}").replace("dependencies", kind);
            assert_eq!(remove(&format!("{HEADED}{rest}")).unwrap(), rest);
        }

        let add = |text: &str| {
            let mut doc = parse_document(text).unwrap();
            let unix =
                Place::on_platform(DepTable::Normal, r#"cfg(family = "unix")"#, &doc).unwrap();
            upsert_dependency(&mut doc, unix, &registry_dep("example/c", "^1")).unwrap();
            check_condition_order(&doc)
        };
        // Both new tables land before the setting that `[target]` holds.
        let linux = r#"[target]
'cfg(os = "linux")'.profile.defines = ["LEVEL=1"]
"#;
        add(linux).unwrap();
        assert_matches!(add(UNIX_LAST), Err(EditError::ReordersConditions));
    }

    #[test]
    fn the_table_of_a_condition_gives_the_source_first() {
        let text = r#"[dependencies]
"example/a" = "^1"

[target.'cfg(os = "linux")'.build-dependencies]
"example/a" = "^1.2"
"#;
        let doc = parse_document(text).unwrap();
        let linux = Place::on_platform(DepTable::Build, r#"cfg(os = "linux")"#, &doc).unwrap();
        let source = declared_source(&doc, &linux, "example/a").unwrap();
        assert_eq!(source.version.as_deref(), Some("^1.2"));
    }

    #[test]
    fn inline_target_tables_stay_inline() {
        let mut doc =
            parse_document("target = { 'cfg(os = \"linux\")' = { profile = {} } }\n").unwrap();
        let place = Place::on_platform(DepTable::Build, r#"cfg(os = "linux")"#, &doc).unwrap();
        upsert_dependency(&mut doc, place, &registry_dep("a", "^1")).unwrap();
        assert_eq!(
            doc.to_string(),
            "target = { 'cfg(os = \"linux\")' = { profile = {} , build-dependencies = { a = \"^1\" } } }\n"
        );
    }

    #[test]
    fn substitute_standard_markers_rewrites_only_marker_fields() {
        let text = r#"# top comment
[package]
name = "core"          # trailing comment
version = "0.1.0"
cxx-standard = { workspace = true }
c-standard = "c11"

[target.core]
type = "library"
sources = ["src/core.cc"]
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            c_standard: Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::CStandard::C11,
            )),
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let out = normalize_standards(text, resolved).unwrap().unwrap();
        assert!(out.contains("cxx-standard = \"c++20\""), "got: {out}");
        assert!(!out.contains("workspace = true"), "got: {out}");
        assert!(out.contains("# top comment"), "got: {out}");
        assert!(out.contains("# trailing comment"), "got: {out}");
        assert!(out.contains("c-standard = \"c11\""), "got: {out}");
        // Idempotent: the rewritten text has no markers left.
        assert_eq!(normalize_standards(&out, resolved).unwrap(), None);
    }

    #[test]
    fn substitute_standard_markers_bakes_bounded_interface_ranges() {
        let text = r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = "c++14"
interface-cxx-standard = { workspace = true }

[target.core]
type = "library"
sources = ["src/core.cc"]
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::CxxStandard::Cxx14,
            )),
            interface_cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::InterfaceRequirement::Requirement(
                    cabin_core::StandardRequirement::bounded(
                        cabin_core::CxxStandard::Cxx11,
                        Some(cabin_core::CxxStandard::Cxx14),
                    )
                    .unwrap(),
                ),
            )),
            ..Default::default()
        };
        let out = normalize_standards(text, resolved).unwrap().unwrap();
        assert!(!out.contains("workspace = true"), "got: {out}");
        let parsed = crate::parse_manifest_str(&out).unwrap();
        assert_eq!(
            parsed.package.unwrap().language.interface_cxx_standard,
            Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::InterfaceRequirement::Requirement(
                    cabin_core::StandardRequirement::bounded(
                        cabin_core::CxxStandard::Cxx11,
                        Some(cabin_core::CxxStandard::Cxx14)
                    )
                    .unwrap()
                )
            ))
        );
    }

    /// What a member publishes means what its workspace declares.
    #[test]
    fn an_inherited_interface_standard_is_written_out() {
        for (c, cxx) in [
            (r#""none""#, r#""c++17""#),
            (r#""c11""#, r#""none""#),
            (
                r#"{ min = "c99", max = "c17" }"#,
                r#"{ min = "c++11", max = "c++14" }"#,
            ),
        ] {
            let manifest = |c: &str, cxx: &str| {
                format!(
                    r#"[package]
name = "core"
version = "0.1.0"
interface-c-standard = {c}
interface-cxx-standard = {cxx}
"#
                )
            };
            let marker = "{ workspace = true }";
            let literal = manifest(c, cxx);
            let mut resolved = crate::parse_manifest_str(&literal)
                .unwrap()
                .package
                .unwrap()
                .language;
            // As the workspace loader hands them over.
            resolved.interface_c_standard = resolved
                .interface_c_standard
                .and_then(cabin_core::StandardDeclaration::value)
                .map(cabin_core::StandardDeclaration::Inherited);
            resolved.interface_cxx_standard = resolved
                .interface_cxx_standard
                .and_then(cabin_core::StandardDeclaration::value)
                .map(cabin_core::StandardDeclaration::Inherited);
            assert_eq!(
                normalize_standards(&manifest(marker, marker), resolved)
                    .unwrap()
                    .as_deref(),
                Some(literal.as_str())
            );
        }
    }

    #[test]
    fn substitute_standard_markers_rewrites_header_table_marker_spelling() {
        let text = r#"[package]
name = "core"
version = "0.1.0"

[package.cxx-standard]
workspace = true
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let out = normalize_standards(text, resolved).unwrap().unwrap();
        assert!(out.contains("cxx-standard = \"c++20\""), "got: {out}");
        assert!(!out.contains("workspace = true"), "got: {out}");
        let parsed = crate::parse_manifest_str(&out).unwrap();
        assert_eq!(
            parsed.package.unwrap().language.cxx_standard,
            Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::CxxStandard::Cxx20
            ))
        );
    }

    #[test]
    fn substitute_standard_markers_emits_byte_exact_output() {
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        // Inline marker: only the marker line's value is replaced.
        let inline = r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = { workspace = true }
"#;
        assert_eq!(
            normalize_standards(inline, resolved).unwrap().unwrap(),
            r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = "c++20"
"#
        );
        // Header-table marker: the key re-renders as `key = "value"`
        // at the end of `[package]`'s value entries.
        let header = r#"[package]
name = "core"
version = "0.1.0"

[package.cxx-standard]
workspace = true
"#;
        assert_eq!(
            normalize_standards(header, resolved).unwrap().unwrap(),
            r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = "c++20"
"#
        );
    }

    #[test]
    fn substitute_standard_markers_rewrites_marker_in_inline_package_table() {
        let text = "package = { name = \"core\", version = \"0.1.0\", cxx-standard = { workspace = true } }\n";
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let out = normalize_standards(text, resolved).unwrap().unwrap();
        assert!(!out.contains("workspace = true"), "got: {out}");
        let parsed = crate::parse_manifest_str(&out).unwrap();
        assert_eq!(
            parsed.package.unwrap().language.cxx_standard,
            Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::CxxStandard::Cxx20
            ))
        );
    }

    #[test]
    fn substitute_standard_markers_rewrites_dotted_key_marker_spelling() {
        let text = r#"[package]
name = "core"
version = "0.1.0"
cxx-standard.workspace = true
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let out = normalize_standards(text, resolved).unwrap().unwrap();
        assert!(!out.contains("workspace = true"), "got: {out}");
        let parsed = crate::parse_manifest_str(&out).unwrap();
        assert_eq!(
            parsed.package.unwrap().language.cxx_standard,
            Some(cabin_core::StandardDeclaration::Declared(
                cabin_core::CxxStandard::Cxx20
            ))
        );
    }

    #[test]
    fn substitute_standard_markers_without_markers_returns_none() {
        let text = r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = "c++20"
"#;
        let resolved = cabin_core::LanguageStandardSettings::default();
        assert_eq!(normalize_standards(text, resolved).unwrap(), None);
    }

    #[test]
    fn substitute_standard_markers_without_resolved_value_errors() {
        let text = r#"[package]
name = "core"
version = "0.1.0"
cxx-standard = { workspace = true }
"#;
        let resolved = cabin_core::LanguageStandardSettings::default();
        let err = normalize_standards(text, resolved).unwrap_err();
        assert_matches!(
            err,
            EditError::MissingResolvedField {
                field: "cxx-standard"
            }
        );
    }

    #[test]
    fn a_marker_without_a_resolved_value_is_refused_by_name() {
        for field in [
            "version",
            "license",
            "description",
            "repository",
            "homepage",
            "documentation",
            "keywords",
            "c-standard",
            "interface-c-standard",
            "interface-cxx-standard",
        ] {
            let version = if field == "version" {
                ""
            } else {
                "version = \"0.1.0\"\n"
            };
            let text =
                format!("[package]\nname = \"core\"\n{version}{field} = {{ workspace = true }}\n");
            assert_matches!(
                normalize_standards(&text, cabin_core::LanguageStandardSettings::default()),
                Err(EditError::MissingResolvedField { field: named }) if named == field
            );
        }
    }

    #[test]
    fn substitute_standard_markers_without_package_table_returns_none() {
        let text = r#"[workspace]
members = ["packages/*"]
cxx-standard = "c++20"
"#;
        let resolved = cabin_core::LanguageStandardSettings::default();
        assert_eq!(normalize_standards(text, resolved).unwrap(), None);
    }

    /// [`normalize_workspace_markers`] of a package with these resolved
    /// standards, in a workspace that shares no dependencies.
    fn normalize_standards(
        text: &str,
        resolved: cabin_core::LanguageStandardSettings,
    ) -> Result<Option<String>, EditError> {
        normalize_workspace_markers(
            text,
            &package_with(resolved),
            &cabin_core::WorkspaceDependencies::new(),
        )
    }

    fn package_with(language: cabin_core::LanguageStandardSettings) -> cabin_core::Package {
        crate::parse_manifest_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
            .unwrap()
            .package
            .unwrap()
            .with_language(language)
    }

    fn dep_requirements(entries: &[(&str, &str)]) -> cabin_core::WorkspaceDependencies {
        let entries: Vec<_> = entries
            .iter()
            .map(|(name, req)| format!("\"{name}\" = \"{req}\""))
            .collect();
        shared_dependencies(&entries.join("\n"))
    }

    fn shared_dependencies(entries: &str) -> cabin_core::WorkspaceDependencies {
        crate::parse_manifest_str(&format!(
            "[workspace]\nmembers = []\n[workspace.dependencies]\n{entries}\n"
        ))
        .unwrap()
        .workspace
        .unwrap()
        .dependencies
    }

    #[test]
    fn a_shared_path_has_no_version_to_substitute_for_a_marker() {
        let text = r"[dependencies]
fmt = { workspace = true }
";
        let dependencies = shared_dependencies(r#"fmt = { path = "lib/fmt" }"#);
        let package = package_with(cabin_core::LanguageStandardSettings::default());
        assert_matches!(
            normalize_workspace_markers(text, &package, &dependencies),
            Err(EditError::MissingWorkspaceDependency { name }) if name == "fmt"
        );
    }

    #[test]
    fn normalize_collapses_marker_only_dependency_to_bare_string() {
        let text = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { workspace = true }
"#;
        let reqs = dep_requirements(&[("fmt", "0.2")]);
        let out = normalize_workspace_markers(
            text,
            &package_with(cabin_core::LanguageStandardSettings::default()),
            &reqs,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "0.2"
"#
        );
        // Idempotent: no markers remain.
        assert_eq!(
            normalize_workspace_markers(
                &out,
                &package_with(cabin_core::LanguageStandardSettings::default()),
                &reqs
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn normalize_swaps_workspace_key_in_place_preserving_siblings() {
        let text = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = { workspace = true, features = ["color"] }
"#;
        let reqs = dep_requirements(&[("fmt", ">=10 <11")]);
        let out = normalize_workspace_markers(
            text,
            &package_with(cabin_core::LanguageStandardSettings::default()),
            &reqs,
        )
        .unwrap()
        .unwrap();
        // version replaces workspace at the same position; siblings
        // and their order survive.
        assert!(
            out.contains("fmt = { version = \">=10 <11\", features = [\"color\"] }"),
            "got: {out}"
        );
        assert!(!out.contains("workspace"), "got: {out}");
    }

    #[test]
    fn normalize_keeps_the_place_and_comments_of_a_marker() {
        let text = r#"[package]
name = "app"
c-standard = { workspace = true }
# the shared standard
cxx-standard.workspace = true # above
version = "0.1.0"

[dependencies]
# formatting
fmt.workspace = true # above
zlib = { workspace = true } # above
# images
png.workspace = true
png.features = ["color"]
jpeg.features = ["color"]
jpeg.workspace = true # above
curl = { workspace = true, features = ["tls"] } # above
zstd = { features = ["dict"], workspace = true, optional = true } # above
last = "1"

[dependencies.ssl]
# above
workspace = true # above
features = ["tls"]
"#;
        let literal = r#"[package]
name = "app"
c-standard = "c17"
# the shared standard
cxx-standard = "c++20" # above
version = "0.1.0"

[dependencies]
# formatting
fmt = "1" # above
zlib = "1" # above
# images
png.version = "1"
png.features = ["color"]
jpeg.features = ["color"]
jpeg.version = "1" # above
curl = { version = "1", features = ["tls"] } # above
zstd = { features = ["dict"], version = "1", optional = true } # above
last = "1"

[dependencies.ssl]
# above
version = "1" # above
features = ["tls"]
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            c_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CStandard::C17,
            )),
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let reqs = dep_requirements(
            &["fmt", "zlib", "png", "jpeg", "curl", "zstd", "ssl"].map(|name| (name, "1")),
        );
        let out = normalize_workspace_markers(text, &package_with(resolved), &reqs)
            .unwrap()
            .unwrap();
        assert_eq!(out, literal);
    }

    #[test]
    fn normalize_keeps_the_comments_of_a_feature_list() {
        let member = |dep: &str, feature_list: &str| {
            format!(
                r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
  # the codec
  codec.{dep}
  # why these
  codec.features = {feature_list} # tail

[dependencies.fmt]
{dep}
# why these
features = {feature_list} # tail
"#
            )
        };
        let shared = shared_dependencies(
            r#"codec = { version = "1", features = ["base"] }
fmt = { version = "1", features = ["base"] }"#,
        );
        let out = normalize_workspace_markers(
            &member("workspace = true", r#"["extra"]"#),
            &package_with(cabin_core::LanguageStandardSettings::default()),
            &shared,
        )
        .unwrap()
        .unwrap();
        assert_eq!(out, member(r#"version = "1""#, r#"["base", "extra"]"#));
    }

    #[test]
    fn normalize_rewrites_one_requirement_in_every_dependency_table() {
        let text = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
gen = { workspace = true }

[build-dependencies]
gen = { workspace = true, targets = ["gen"] }

[dev-dependencies]
gen = "^1.2"
gtest = { workspace = true }
"#;
        let reqs = dep_requirements(&[("gen", "^1"), ("gtest", "^1.14")]);
        let out = normalize_workspace_markers(
            text,
            &package_with(cabin_core::LanguageStandardSettings::default()),
            &reqs,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
gen = "^1"

[build-dependencies]
gen = { version = "^1", targets = ["gen"] }

[dev-dependencies]
gen = "^1.2"
gtest = "^1.14"
"#
        );
    }

    #[test]
    fn normalize_handles_dotted_and_header_table_dep_marker_spellings() {
        let reqs = dep_requirements(&[("fmt", "0.2")]);
        for text in [
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt.workspace = true
"#,
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies.fmt]
workspace = true
"#,
        ] {
            let out = normalize_workspace_markers(
                text,
                &package_with(cabin_core::LanguageStandardSettings::default()),
                &reqs,
            )
            .unwrap()
            .unwrap();
            assert!(!out.contains("workspace"), "got: {out}");
            let parsed = crate::parse_manifest_str(&out).unwrap();
            let pkg = parsed.package.unwrap();
            assert_eq!(pkg.dependencies.len(), 1);
            assert_matches!(
                &pkg.dependencies[0].source,
                cabin_core::DependencySource::Version(req) if req.to_string().starts_with("^0.2"),
                "unexpected source: {:?}",
                pkg.dependencies[0].source
            );
        }
    }

    #[test]
    fn normalize_rewrites_marker_in_inline_dependencies_table() {
        // The inline parent spelling is only TOML-legal at the
        // document root, before the first `[header]`.
        let text = r#"dependencies = { fmt = { workspace = true } }

[package]
name = "app"
version = "0.1.0"
"#;
        let reqs = dep_requirements(&[("fmt", "0.2")]);
        let out = normalize_workspace_markers(
            text,
            &package_with(cabin_core::LanguageStandardSettings::default()),
            &reqs,
        )
        .unwrap()
        .unwrap();
        assert!(!out.contains("workspace"), "got: {out}");
        let parsed = crate::parse_manifest_str(&out).unwrap();
        let pkg = parsed.package.unwrap();
        assert_eq!(pkg.dependencies.len(), 1);
        assert_matches!(
            &pkg.dependencies[0].source,
            cabin_core::DependencySource::Version(req) if req.to_string().starts_with("^0.2"),
            "unexpected source: {:?}",
            pkg.dependencies[0].source
        );
    }

    #[test]
    fn normalize_handles_standards_and_deps_in_one_pass() {
        let text = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = { workspace = true }

[dependencies]
fmt = { workspace = true }
"#;
        let resolved = cabin_core::LanguageStandardSettings {
            cxx_standard: Some(cabin_core::StandardDeclaration::Inherited(
                cabin_core::CxxStandard::Cxx20,
            )),
            ..Default::default()
        };
        let reqs = dep_requirements(&[("fmt", "0.2")]);
        let out = normalize_workspace_markers(text, &package_with(resolved), &reqs)
            .unwrap()
            .unwrap();
        assert_eq!(
            out,
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++20"

[dependencies]
fmt = "0.2"
"#
        );
    }

    fn without_uses(manifest: &str, name: &str) -> (Vec<String>, String) {
        let mut doc: DocumentMut = manifest.parse().unwrap();
        let places = remove_dependency_uses(&mut doc, name);
        (places, doc.to_string())
    }

    /// A use stays only where a declaration that is left makes it work:
    /// the resolver and the planner refuse the rest.
    #[test]
    fn uses_stay_with_a_declaration_that_serves_them() {
        let uses = r#"
[features]
enable = ["dep:x"]
request = ["x/f"]

[target.app]
type = "executable"
deps = ["x"]

[target.check]
type = "test"
deps = ["x:lib"]

[target.demo]
type = "example"
deps = [{ name = "x", public = true }]
"#;
        let all = [
            "features.enable",
            "features.request",
            "target.app.deps",
            "target.check.deps",
            "target.demo.deps",
        ];
        for (declared, dropped) in [
            ("", &all[..]),
            ("[dependencies]\nx = '1'", &all[..1]),
            (
                "[dependencies]\nx = { version = '1', optional = true }",
                &[],
            ),
            ("[target.'cfg(windows)'.dependencies]\nx = '1'", &all[..1]),
            ("[dev-dependencies]\nx = '1'", &all[..3]),
            (
                "[build-dependencies]\nx = '1'",
                &[all[0], all[2], all[3], all[4]],
            ),
            (
                "[build-dependencies]\nx = { version = '1', optional = true }",
                &all[2..],
            ),
            // `x:lib` is a target of this package, and `x` one of its own.
            ("[package]\nname = 'x'", &[all[0], all[1], all[2], all[4]]),
            ("[target.x]\ntype = 'library'", &[all[0], all[1], all[3]]),
        ] {
            let (places, _) = without_uses(&format!("{declared}\n{uses}"), "x");
            assert_eq!(places, dropped, "{declared}");
        }
    }

    #[test]
    fn uses_in_arrays_of_tables_go_too() {
        let (places, left) = without_uses(
            r#"[[target.app.deps]]
name = "x"

[[target.app.deps]]
name = "y"
public = true
"#,
            "x",
        );
        assert_eq!(places, ["target.app.deps"]);
        assert_eq!(
            left.trim_start(),
            r#"[[target.app.deps]]
name = "y"
public = true
"#
        );
    }

    /// A comment goes with the entry whose line it ends or precedes, and
    /// every other entry keeps its own.
    #[test]
    fn removing_a_use_keeps_the_comments_and_layout_of_the_rest() {
        for (before, after) in [
            (r#"["x"]"#, "[]"),
            (r#"["x", "y"]"#, r#"["y"]"#),
            (r#"[ "y", "x" ]"#, r#"[ "y" ]"#),
            (r#"["y", "x", "z"]"#, r#"["y", "z"]"#),
            (
                r#"[
    "y", # about y
    # about x
    "x", # about x
    "x:lib", # about x
    # about z
    "z"
]"#,
                r#"[
    "y", # about y
    # about z
    "z"
]"#,
            ),
            (
                r#"[ # list
    "x", # about x
    "y",
]"#,
                r#"[ # list
    "y",
]"#,
            ),
            (
                r#"[
    "y", # about y
    "x" # about x
]"#,
                r#"[
    "y" # about y
]"#,
            ),
            (
                r#"[
    "y", # about y
    "x"]"#,
                r#"[
    "y" # about y
]"#,
            ),
            (
                r#"[
    "y",
    "x",
]"#,
                r#"[
    "y",
]"#,
            ),
        ] {
            let manifest = |list: &str| format!("[target.app]\ndeps = {list}\n");
            let (_, left) = without_uses(&manifest(before), "x");
            assert_eq!(left, manifest(after));
        }
    }
}
