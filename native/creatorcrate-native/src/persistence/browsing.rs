//! The application catalogue as the web frontend's pages read it: projects,
//! the assets of one project, the assets of every active project, one
//! release's asset management and the asset pickers; and what the frontend's
//! plans of processing read of it. Fixed statements chosen by typed queries
//! (`crate::catalogue` decodes and bounds them); every value from outside is
//! bound, never part of the text.
//!
//! Each read runs inside one read transaction ([`Store::read`]) and writes
//! its rows as SQLite gives them into the read's own storage
//! ([`Snapshot`]), so everything one read tells is one snapshot and no row
//! collection is ever built. What belongs to one row (an asset's tags and
//! releases) follows that row.
//!
//! What the rows show decides nothing: a write that depends on one decides
//! it again in its own transaction.

use rusqlite::types::Value;
use rusqlite::{Statement, ToSql, params, params_from_iter};

use super::Store;
use super::initialize::functions::JS_LOWER;
use crate::reads::snapshot::{Halt, Snapshot};
use crate::scan::scheduled::GENERATION_CHANGED;

/// The projects neither archived nor of the archived status, in the order
/// they are offered and scanned in.
const ACTIVE_PROJECTS: &str = "FROM projects WHERE archived_at IS NULL AND status <> 'archived' ORDER BY title COLLATE NOCASE ASC, id ASC";

type Written = Result<(), Halt>;

/// The first value of each record: what the rest of it is.
pub mod tag {
    /// Totals and the page answered, by read.
    pub const HEAD: u8 = 1;
    /// A project, every column of its record.
    pub const PROJECT: u8 = 2;
    /// A category: id, display name, directory slug, display order, enabled.
    pub const CATEGORY: u8 = 3;
    /// A lowercased extension; 1 when it is outside the scope asked for.
    pub const EXTENSION: u8 = 4;
    /// A tag of the catalogue, in its order: id, display and normalized name.
    pub const TAG: u8 = 5;
    /// An asset, by read.
    pub const ASSET: u8 = 6;
    /// The last asset's own tag: its id.
    pub const ASSET_TAG: u8 = 7;
    /// A release using the last asset: id, title, publication date, archival,
    /// role, order.
    pub const ASSET_RELEASE: u8 = 8;
    /// An asset of the complete slideshow.
    pub const SLIDE: u8 = 9;
    /// A category's (or no category's) assets: total, missing.
    pub const NAVIGATION: u8 = 10;
    /// A project's tag: project id, tag id.
    pub const PROJECT_TAG: u8 = 11;
    /// A project's asset totals: project id, all, missing.
    pub const SUMMARY: u8 = 12;
    /// The last summary's primary image: the selection, then its asset.
    pub const PRIMARY: u8 = 13;
    /// The last summary's tag: its display name.
    pub const SUMMARY_TAG: u8 = 14;
    /// Active projects of one status: status, count.
    pub const STATUS: u8 = 15;
    /// A project choice: id, title, then by read.
    pub const OPTION: u8 = 16;
    /// The release, with its project's status.
    pub const RELEASE: u8 = 17;
    /// A saved member, by whether the release is read-only.
    pub const MEMBER: u8 = 18;
    /// Assets by category: all, present, present and not saved.
    pub const AGGREGATE: u8 = 19;
    /// An asset asked for by id that the page does not hold.
    pub const HYDRATED: u8 = 20;
    /// A project the library's assets belong to, told once for all of them:
    /// id, title, status, type, directory.
    pub const OWNER: u8 = 21;
    /// A project the application's own scans scan: id.
    pub const SCANNED: u8 = 175;
    /// None is told, as older projects are still being adopted: nothing.
    pub const ADOPTING: u8 = 176;
    /// What a project's page tells of its directory's ownership.
    pub const OWNERSHIP: u8 = 177;
    /// A generated file that is recorded beside the assets, every column of
    /// its record.
    pub const ARTIFACT: u8 = 178;
    /// An asset a published release has: its id.
    pub const PUBLISHED: u8 = 179;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    All,
    Present,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Usage {
    All,
    Used,
    Unused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Filename,
    Modified,
    Size,
    Category,
    /// By project title; only across projects.
    Project,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Category {
    All,
    Uncategorized,
    Id(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub sort: Sort,
    pub descending: bool,
}

/// The page asked for: `size` is `None` for every row at once. A page beyond
/// the last is the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paging {
    pub page: i64,
    pub size: Option<i64>,
}

impl Paging {
    /// The page answered of `total` rows, how many pages there are, and the
    /// rows skipped.
    fn within(self, total: i64) -> (i64, i64, i64) {
        let Some(size) = self.size else { return (1, 1, 0) };
        let pages = ((total + size - 1) / size).max(1);
        let page = self.page.clamp(1, pages);
        (page, pages, (page - 1) * size)
    }
}

/// What both asset browsers filter by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filters {
    pub search: Option<String>,
    /// Lowercased, without their dot.
    pub extensions: Vec<String>,
    pub presence: Presence,
    pub usage: Usage,
    pub tags: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectAssets {
    pub project: i64,
    pub filters: Filters,
    pub category: Category,
    pub order: Order,
}

/// Which projects and categories the assets of every project come from.
/// `None` restricts nothing; an empty list matches nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub projects: Option<Vec<i64>>,
    pub types: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryAssets {
    pub scope: Scope,
    pub filters: Filters,
    /// Directory slugs; `None` restricts nothing.
    pub categories: Option<Vec<String>>,
    pub uncategorized: bool,
    pub order: Order,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSort {
    Updated,
    Created,
    Title,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectList {
    pub statuses: Vec<String>,
    pub types: Vec<String>,
    pub search: Option<String>,
    pub tags: Vec<i64>,
    pub projects: Option<Vec<i64>>,
    pub include_archived: bool,
    pub sort: ProjectSort,
    pub descending: bool,
    pub tie_break_by_id: bool,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedAssets {
    pub release: i64,
    /// Lowercased as the application lowercases it.
    pub search: Option<String>,
    pub extension: Option<String>,
    pub category: Option<i64>,
    pub saved_only: bool,
    pub paging: Paging,
    /// Assets to describe although the page does not hold them.
    pub described: Vec<i64>,
}

/// Where a picker's next page starts: after this title or filename and id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct After {
    pub text: String,
    pub id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picking {
    pub query: String,
    pub after: Option<After>,
    /// `None` for every row.
    pub limit: Option<i64>,
}

/// Conditions joined by AND, with their values in order.
#[derive(Default)]
pub(super) struct Conditions {
    terms: Vec<String>,
    values: Vec<Value>,
}

impl Conditions {
    pub(super) fn all(&mut self, term: impl Into<String>) {
        self.terms.push(term.into());
    }

    pub(super) fn with(&mut self, term: impl Into<String>, values: impl IntoIterator<Item = Value>) {
        self.terms.push(term.into());
        self.values.extend(values);
    }

    pub(super) fn sql(&self) -> String {
        if self.terms.is_empty() { "1".to_owned() } else { self.terms.join(" AND ") }
    }

    pub(super) fn params(&self) -> impl Iterator<Item = &Value> {
        self.values.iter()
    }
}

/// A list bound as one value and read back with `json_each`.
pub(super) fn list<T: serde::Serialize>(items: &[T]) -> Value {
    Value::Text(serde_json::to_string(items).expect("numbers and strings are JSON"))
}

const EACH: &str = "(SELECT value FROM json_each(?))";
pub(super) const ACTIVE_PROJECT: &str = "p.archived_at IS NULL AND p.status <> 'archived'";
const CATEGORY_JOIN: &str = "LEFT JOIN project_asset_categories c ON c.project_id = a.project_id AND c.id = a.category_id";
const USED: &str = "EXISTS (SELECT 1 FROM release_assets ra JOIN releases r ON r.id = ra.release_id WHERE ra.asset_id = a.id AND r.project_id = a.project_id)";
const PROJECT_COLUMNS: &str =
    "id, title, slug, description, notes, status, project_type, patreon_url, created_at, updated_at, archived_at, project_dir";
/// What presenting an asset takes: the values of [`tag::ASSET`] in every
/// asset read, before those the read adds.
const ASSET_COLUMNS: &str = "a.id, a.category_id, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type, \
     a.size_bytes, a.modified_at, a.source_animated, a.source_generation, a.is_present, a.last_seen_at, a.missing_since";
/// [`tag::ASSET`] and [`tag::HYDRATED`] of a release's asset management.
const MANAGED_COLUMNS: &str = "a.id, a.category_id, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type, \
     a.size_bytes, a.modified_at, a.source_animated, a.source_generation, a.is_present";
/// [`tag::ASSET`] of what processing reads: an asset's whole record but for
/// its output's provenance.
const PROCESSED_COLUMNS: &str = "a.id, a.project_id, a.category_id, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type, \
     a.size_bytes, a.modified_at, a.source_animated, a.source_generation, a.is_present, a.last_seen_at, a.missing_since, a.generated_by, \
     a.generated_source_asset_id, a.generated_source_relative_path, a.generated_mode, a.generated_variant, a.generated_output_sha256, \
     a.generated_watermark_id, a.created_at, a.updated_at";
/// [`tag::SLIDE`], and the asset of [`tag::PRIMARY`].
pub(super) const SLIDE_COLUMNS: &str = "a.id, a.project_id, a.relative_path, a.filename, a.extension, a.mime_type, a.is_present, \
     a.size_bytes, a.modified_at, a.source_animated, a.source_generation";
const MANAGED_FROM: &str = "FROM releases r JOIN assets a ON a.project_id = r.project_id \
     LEFT JOIN release_assets ra ON ra.release_id = r.id AND ra.asset_id = a.id";

/// `text` as a literal operand of `LIKE ... ESCAPE '\'`, anywhere.
pub(super) fn containing(text: &str) -> Value {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for character in text.chars() {
        if matches!(character, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('%');
    Value::Text(pattern)
}

pub(super) fn direction(descending: bool) -> &'static str {
    if descending { "DESC" } else { "ASC" }
}

/// The browsers' orders. Each ends with the id, so it is total, and assets
/// without the sorted value come last in either direction.
fn asset_order(order: Order) -> String {
    let dir = direction(order.descending);
    match order.sort {
        Sort::Filename => format!("a.filename COLLATE NOCASE {dir}, a.id ASC"),
        Sort::Modified => format!("(a.modified_at IS NULL) ASC, a.modified_at {dir}, a.id ASC"),
        Sort::Size => format!("(a.size_bytes IS NULL) ASC, a.size_bytes {dir}, a.id ASC"),
        Sort::Category => format!(
            "(a.category_id IS NULL) ASC, c.display_order {dir}, a.category_id {dir}, a.nested_path COLLATE NOCASE {dir}, \
             a.filename COLLATE NOCASE {dir}, a.id ASC"
        ),
        Sort::Project => format!("p.title COLLATE NOCASE {dir}, p.id ASC, a.id ASC"),
    }
}

fn filter(conditions: &mut Conditions, filters: &Filters) {
    if let Some(search) = &filters.search {
        conditions.with(
            "(a.filename COLLATE NOCASE LIKE ? ESCAPE '\\' OR a.relative_path COLLATE NOCASE LIKE ? ESCAPE '\\')",
            [containing(search), containing(search)],
        );
    }
    if !filters.extensions.is_empty() {
        conditions.with(format!("LOWER(a.extension) IN {EACH}"), [list(&filters.extensions)]);
    }
    match filters.presence {
        Presence::All => {}
        Presence::Present => conditions.all("a.is_present = 1"),
        Presence::Missing => conditions.all("a.is_present = 0"),
    }
    match filters.usage {
        Usage::All => {}
        Usage::Used => conditions.all(USED),
        Usage::Unused => conditions.all(format!("NOT {USED}")),
    }
    // An asset has its own tags and those of its project.
    if !filters.tags.is_empty() {
        conditions.with(
            format!(
                "(EXISTS (SELECT 1 FROM asset_tags t WHERE t.asset_id = a.id AND t.tag_id IN {EACH}) \
                 OR EXISTS (SELECT 1 FROM project_tags t WHERE t.project_id = a.project_id AND t.tag_id IN {EACH}))"
            ),
            [list(&filters.tags), list(&filters.tags)],
        );
    }
}

fn project_conditions(query: &ProjectAssets) -> Conditions {
    let mut conditions = Conditions::default();
    conditions.with("a.project_id = ?", [Value::Integer(query.project)]);
    filter(&mut conditions, &query.filters);
    match query.category {
        Category::All => {}
        Category::Uncategorized => conditions.all("a.category_id IS NULL"),
        Category::Id(id) => conditions.with("a.category_id = ?", [Value::Integer(id)]),
    }
    conditions
}

fn scoped(conditions: &mut Conditions, scope: &Scope) {
    if let Some(projects) = &scope.projects {
        conditions.with(format!("a.project_id IN {EACH}"), [list(projects)]);
    }
    if let Some(types) = &scope.types {
        conditions.with(format!("p.project_type IN {EACH}"), [list(types)]);
    }
}

fn library_conditions(query: &LibraryAssets) -> Conditions {
    let mut conditions = Conditions::default();
    filter(&mut conditions, &query.filters);
    conditions.all(ACTIVE_PROJECT);
    scoped(&mut conditions, &query.scope);
    if query.categories.is_some() || query.uncategorized {
        let slugs = query.categories.as_deref().unwrap_or_default();
        let named = format!(
            "EXISTS (SELECT 1 FROM project_asset_categories f WHERE f.project_id = a.project_id AND f.id = a.category_id \
             AND f.directory_slug COLLATE NOCASE IN {EACH})"
        );
        let term = if query.uncategorized { format!("(a.category_id IS NULL OR {named})") } else { named };
        conditions.with(term, [list(slugs)]);
    }
    conditions
}

/// A release's assets as its management filters them. A saved member no
/// longer present always matches, so that it can be kept or removed; a
/// missing asset that is not saved never does.
fn managed_conditions(query: &ManagedAssets, project: i64) -> Conditions {
    let mut conditions = Conditions::default();
    conditions.with("r.id = ? AND a.project_id = ?", [Value::Integer(query.release), Value::Integer(project)]);
    if query.saved_only {
        conditions.all("ra.asset_id IS NOT NULL");
    }
    let mut present = Conditions::default();
    present.all("a.is_present = 1");
    if let Some(category) = query.category {
        present.with("a.category_id = ?", [Value::Integer(category)]);
    }
    if let Some(extension) = &query.extension {
        present.with(format!("{JS_LOWER}(a.extension) = ?"), [Value::Text(extension.clone())]);
    }
    if let Some(search) = &query.search {
        present.with(format!("instr({JS_LOWER}(a.filename), ?) > 0"), [Value::Text(search.clone())]);
    }
    let either = format!("((ra.asset_id IS NOT NULL AND a.is_present IS NOT 1) OR ({}))", present.sql());
    conditions.with(either, present.values);
    conditions
}

fn list_conditions(query: &ProjectList) -> Conditions {
    let mut conditions = Conditions::default();
    if let Some(projects) = &query.projects {
        conditions.with(format!("projects.id IN {EACH}"), [list(projects)]);
    }
    if !query.include_archived {
        conditions.all("archived_at IS NULL AND status <> 'archived'");
    }
    if !query.statuses.is_empty() {
        let archived = query.statuses.iter().any(|status| status == "archived");
        let active: Vec<&String> = query.statuses.iter().filter(|status| *status != "archived").collect();
        let archival = if archived { "archived_at IS NOT NULL OR status = 'archived' OR " } else { "" };
        conditions.with(format!("({archival}status IN {EACH})"), [list(&active)]);
    }
    if !query.types.is_empty() {
        conditions.with(format!("project_type IN {EACH}"), [list(&query.types)]);
    }
    if let Some(search) = &query.search {
        conditions.with(
            "(title LIKE ? ESCAPE '\\' OR description LIKE ? ESCAPE '\\' OR notes LIKE ? ESCAPE '\\')",
            std::array::from_fn::<_, 3, _>(|_| containing(search)),
        );
    }
    if !query.tags.is_empty() {
        conditions.with(
            format!("EXISTS (SELECT 1 FROM project_tags t WHERE t.project_id = projects.id AND t.tag_id IN {EACH})"),
            [list(&query.tags)],
        );
    }
    conditions
}

/// What follows each asset of a browser: its own tags, then its releases.
struct Following<'s> {
    tags: Statement<'s>,
    releases: Statement<'s>,
}

impl Following<'_> {
    fn write(&mut self, out: &mut Snapshot<'_>, asset: i64) -> Written {
        rows(out, tag::ASSET_TAG, &mut self.tags, [asset])?;
        rows(out, tag::ASSET_RELEASE, &mut self.releases, [asset])
    }
}

/// Writes every row of `statement` as a record of `kind`.
pub(super) fn rows(out: &mut Snapshot<'_>, kind: u8, statement: &mut Statement<'_>, params: impl rusqlite::Params) -> Written {
    let mut rows = statement.query(params)?;
    while let Some(row) = rows.next()? {
        out.row(kind, row)?;
    }
    Ok(())
}

impl Store {
    fn all(&self, out: &mut Snapshot<'_>, kind: u8, sql: &str, params: impl rusqlite::Params) -> Written {
        rows(out, kind, &mut self.conn.prepare(sql)?, params)
    }

    fn count<'v>(&self, sql: &str, params: impl IntoIterator<Item = &'v Value>) -> Result<i64, Halt> {
        Ok(self.conn.query_row(sql, params_from_iter(params), |row| row.get(0))?)
    }

    fn following(&self) -> Result<Following<'_>, Halt> {
        Ok(Following {
            tags: self.conn.prepare("SELECT t.tag_id FROM asset_tags t WHERE t.asset_id = ?")?,
            releases: self.conn.prepare(
                "SELECT r.id, r.title, r.published_date, r.archived_at, ra.role, ra.sort_order \
                 FROM release_assets ra JOIN releases r ON r.id = ra.release_id JOIN assets a ON a.id = ra.asset_id \
                 WHERE ra.asset_id = ? AND r.project_id = a.project_id ORDER BY r.title COLLATE NOCASE ASC, r.id ASC",
            )?,
        })
    }

    /// Writes the assets `sql` selects, each with what follows it. The first
    /// column is the asset's id.
    fn assets<'v>(&self, out: &mut Snapshot<'_>, sql: &str, params: impl IntoIterator<Item = &'v dyn ToSql>) -> Written {
        let mut following = self.following()?;
        let mut statement = self.conn.prepare(sql)?;
        let mut rows = statement.query(params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            out.row(tag::ASSET, row)?;
            following.write(out, row.get(0)?)?;
        }
        Ok(())
    }

    fn tag_catalogue(&self, out: &mut Snapshot<'_>) -> Written {
        self.all(
            out,
            tag::TAG,
            "SELECT id, display_name, normalized_name FROM tags \
             ORDER BY display_name COLLATE NOCASE ASC, normalized_name ASC, id ASC",
            [],
        )
    }

    fn project(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(out, tag::PROJECT, &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?"), [project])
    }

    pub(super) fn categories(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(
            out,
            tag::CATEGORY,
            "SELECT id, display_name, directory_slug, display_order, enabled FROM project_asset_categories \
             WHERE project_id = ? ORDER BY display_order ASC, id ASC",
            [project],
        )
    }

    fn project_tags(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(out, tag::PROJECT_TAG, "SELECT project_id, tag_id FROM project_tags WHERE project_id = ?", [project])
    }

    fn project_extensions(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(
            out,
            tag::EXTENSION,
            "SELECT DISTINCT LOWER(extension) AS extension, 0 FROM assets WHERE project_id = ? AND extension <> '' \
             ORDER BY extension COLLATE NOCASE ASC",
            [project],
        )
    }

    fn navigation(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(
            out,
            tag::NAVIGATION,
            "SELECT category_id, COUNT(*), SUM(CASE WHEN is_present = 0 THEN 1 ELSE 0 END) FROM assets \
             WHERE project_id = ? GROUP BY category_id",
            [project],
        )
    }

    /// What a project's asset pages are normalized and framed with: the
    /// project (none when it does not exist), its categories, extensions and
    /// navigation counts, the tag catalogue and, of the extensions
    /// `requested`, those only other projects have.
    pub fn browse_project(&self, out: &mut Snapshot<'_>, project: i64, requested: &[String]) -> Written {
        self.project(out, project)?;
        self.categories(out, project)?;
        self.project_extensions(out, project)?;
        if !requested.is_empty() {
            self.all(
                out,
                tag::EXTENSION,
                &format!(
                    "SELECT DISTINCT LOWER(extension), 1 FROM assets WHERE extension <> '' AND LOWER(extension) IN {EACH} \
                     AND LOWER(extension) NOT IN (SELECT LOWER(extension) FROM assets WHERE project_id = ?)"
                ),
                params![list(requested), project],
            )?;
        }
        self.navigation(out, project)?;
        self.tag_catalogue(out)
    }

    /// One page (or all) of a project's assets, each with its tags and
    /// releases, and the complete slideshow when `slideshow`. The head holds
    /// the total, the page answered and the pages there are.
    pub fn browse_project_assets(&self, out: &mut Snapshot<'_>, query: &ProjectAssets, paging: Paging, slideshow: bool) -> Written {
        let conditions = project_conditions(query);
        let (matching, order) = (conditions.sql(), asset_order(query.order));
        let total = self.count(&format!("SELECT COUNT(*) FROM assets a WHERE {matching}"), conditions.params())?;
        let (page, pages, skipped) = paging.within(total);
        out.numbers(tag::HEAD, &[total, page, pages])?;
        self.categories(out, query.project)?;
        self.tag_catalogue(out)?;
        self.project_tags(out, query.project)?;
        let limit = paging.size.unwrap_or(-1);
        self.assets(
            out,
            &format!("SELECT {ASSET_COLUMNS} FROM assets a {CATEGORY_JOIN} WHERE {matching} ORDER BY {order} LIMIT ? OFFSET ?"),
            conditions.params().map(|value| value as &dyn ToSql).chain([&limit as &dyn ToSql, &skipped]),
        )?;
        if slideshow {
            self.all(
                out,
                tag::SLIDE,
                &format!("SELECT {SLIDE_COLUMNS} FROM assets a {CATEGORY_JOIN} WHERE {matching} ORDER BY {order}"),
                params_from_iter(conditions.params()),
            )?;
        }
        Ok(())
    }

    /// One asset of a project and where it stands among those that match: the
    /// head holds its position, its neighbours' ids and the matching total,
    /// the first three null when it does not match. Nothing of an asset the
    /// project does not have.
    pub fn browse_project_asset(&self, out: &mut Snapshot<'_>, query: &ProjectAssets, asset: i64) -> Written {
        self.project(out, query.project)?;
        self.categories(out, query.project)?;
        self.project_extensions(out, query.project)?;
        let conditions = project_conditions(query);
        let order = asset_order(query.order);
        let values: Vec<Value> =
            conditions.params().cloned().chain([Value::Integer(query.project), Value::Integer(asset)]).collect();
        self.all(
            out,
            tag::HEAD,
            &format!(
                "WITH filtered AS (SELECT a.id, ROW_NUMBER() OVER (ORDER BY {order}) AS position, \
                 LAG(a.id) OVER (ORDER BY {order}) AS previous, LEAD(a.id) OVER (ORDER BY {order}) AS next \
                 FROM assets a {CATEGORY_JOIN} WHERE {}) \
                 SELECT f.position, f.previous, f.next, (SELECT COUNT(*) FROM filtered) FROM assets a \
                 LEFT JOIN filtered f ON f.id = a.id WHERE a.project_id = ? AND a.id = ?",
                conditions.sql()
            ),
            params_from_iter(&values),
        )?;
        self.assets(
            out,
            &format!("SELECT {ASSET_COLUMNS} FROM assets a WHERE a.project_id = ? AND a.id = ?"),
            [&query.project as &dyn ToSql, &asset],
        )
    }

    /// Every asset of one category of a project, whatever any page shows or
    /// filters, each with its tags and releases.
    pub fn browse_category(&self, out: &mut Snapshot<'_>, project: i64, category: i64, order: Order) -> Written {
        self.categories(out, project)?;
        self.tag_catalogue(out)?;
        self.project_tags(out, project)?;
        self.assets(
            out,
            &format!(
                "SELECT {ASSET_COLUMNS}, a.created_at, a.updated_at FROM assets a {CATEGORY_JOIN} \
                 WHERE a.project_id = ? AND a.category_id = ? ORDER BY {}",
                asset_order(order)
            ),
            [&project as &dyn ToSql, &category],
        )
    }

    /// The ids of every asset of a project.
    pub fn browse_asset_ids(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.all(out, tag::ASSET, "SELECT id FROM assets WHERE project_id = ? ORDER BY id ASC", [project])
    }

    /// Whether the project has the asset, present or missing.
    pub fn project_has_asset(&self, project: i64, asset: i64) -> rusqlite::Result<bool> {
        self.conn
            .query_row("SELECT EXISTS (SELECT 1 FROM assets WHERE id = ? AND project_id = ?)", [asset, project], |row| row.get(0))
    }

    /// The lowercased extensions of the assets in `scope`, of active projects
    /// or of every one.
    pub fn browse_extensions(&self, out: &mut Snapshot<'_>, scope: &Scope, include_archived: bool) -> Written {
        let mut conditions = Conditions::default();
        if !include_archived {
            conditions.all(ACTIVE_PROJECT);
        }
        conditions.all("a.extension <> ''");
        scoped(&mut conditions, scope);
        self.all(
            out,
            tag::EXTENSION,
            &format!(
                "SELECT DISTINCT LOWER(a.extension) AS extension, 0 FROM assets a JOIN projects p ON p.id = a.project_id \
                 WHERE {} ORDER BY extension COLLATE NOCASE ASC",
                conditions.sql()
            ),
            params_from_iter(conditions.params()),
        )
    }

    /// What the asset library is normalized and framed with: whether any
    /// active project has an asset (the head), the default categories, the
    /// extensions in `scope`, the active projects and the tag catalogue.
    pub fn browse_library(&self, out: &mut Snapshot<'_>, scope: &Scope) -> Written {
        let any = self.count(
            &format!("SELECT EXISTS (SELECT 1 FROM assets a JOIN projects p ON p.id = a.project_id WHERE {ACTIVE_PROJECT})"),
            [],
        )?;
        out.numbers(tag::HEAD, &[any])?;
        self.all(
            out,
            tag::CATEGORY,
            "SELECT id, display_name, directory_slug, display_order, enabled FROM asset_category_defaults \
             ORDER BY display_order ASC, id ASC",
            [],
        )?;
        self.browse_extensions(out, scope, false)?;
        self.active_projects(out)?;
        self.tag_catalogue(out)
    }

    /// One page (or all) of the assets of every active project, as
    /// [`Store::browse_project_assets`]; each asset names its category and
    /// its project's id. Every matching project and its own tags come first.
    pub fn browse_library_assets(&self, out: &mut Snapshot<'_>, query: &LibraryAssets, paging: Paging, slideshow: bool) -> Written {
        let conditions = library_conditions(query);
        let from = "FROM assets a JOIN projects p ON p.id = a.project_id";
        let (matching, order) = (conditions.sql(), asset_order(query.order));
        let total = self.count(&format!("SELECT COUNT(*) {from} WHERE {matching}"), conditions.params())?;
        let (page, pages, skipped) = paging.within(total);
        out.numbers(tag::HEAD, &[total, page, pages])?;
        self.tag_catalogue(out)?;
        self.all(
            out,
            tag::OWNER,
            &format!(
                "SELECT id, title, status, project_type, project_dir FROM projects \
                 WHERE id IN (SELECT a.project_id {from} WHERE {matching})"
            ),
            params_from_iter(conditions.params()),
        )?;
        self.all(
            out,
            tag::PROJECT_TAG,
            &format!(
                "SELECT t.project_id, t.tag_id FROM project_tags t WHERE t.project_id IN (SELECT a.project_id {from} WHERE {matching})"
            ),
            params_from_iter(conditions.params()),
        )?;
        let limit = paging.size.unwrap_or(-1);
        self.assets(
            out,
            &format!(
                "SELECT {ASSET_COLUMNS}, a.project_id, c.display_name, c.directory_slug, c.enabled \
                 {from} {CATEGORY_JOIN} WHERE {matching} ORDER BY {order} LIMIT ? OFFSET ?"
            ),
            conditions.params().map(|value| value as &dyn ToSql).chain([&limit as &dyn ToSql, &skipped]),
        )?;
        if slideshow {
            self.all(
                out,
                tag::SLIDE,
                &format!("SELECT {SLIDE_COLUMNS} {from} {CATEGORY_JOIN} WHERE {matching} ORDER BY {order}"),
                params_from_iter(conditions.params()),
            )?;
        }
        Ok(())
    }

    fn active_projects(&self, out: &mut Snapshot<'_>) -> Written {
        self.all(out, tag::OPTION, &format!("SELECT id, title {ACTIVE_PROJECTS}"), [])
    }

    /// The projects the application's own scans scan: every active one, by id,
    /// in their order, for whoever serves this database `generation`.
    pub(crate) fn browse_scanned_projects(&self, out: &mut Snapshot<'_>, generation: &str) -> Written {
        if generation != self.generation() {
            return Err(Halt::Refused(GENERATION_CHANGED, "the application database is not the one the read is about"));
        }
        // A project adoption has not looked at yet would only be refused, and
        // which ones those are is not known before it has looked at them all.
        if !super::ownership::adopted(&self.conn)? {
            return self.all(out, tag::ADOPTING, "SELECT 1", []);
        }
        self.all(out, tag::SCANNED, &format!("SELECT id {ACTIVE_PROJECTS}"), [])
    }

    /// The project choices of a filter: every active project, then those of
    /// `selected` that are not.
    pub fn browse_project_options(&self, out: &mut Snapshot<'_>, selected: &[i64]) -> Written {
        self.active_projects(out)?;
        self.all(
            out,
            tag::OPTION,
            &format!(
                "SELECT id, title FROM projects WHERE id IN {EACH} AND (archived_at IS NOT NULL OR status = 'archived') ORDER BY id ASC"
            ),
            [list(selected)],
        )
    }

    /// Every project with its status and archival.
    pub fn browse_calendar_projects(&self, out: &mut Snapshot<'_>) -> Written {
        self.all(
            out,
            tag::OPTION,
            "SELECT id, title, status, archived_at FROM projects ORDER BY title COLLATE NOCASE ASC, id ASC",
            [],
        )
    }

    /// One project's record, none when it does not exist.
    pub fn browse_project_record(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.project(out, project)
    }

    /// One project's record and its categories in their order; then the other
    /// project that has `asked`, if one has it ([`tag::OPTION`]).
    pub fn browse_project_categories(&self, out: &mut Snapshot<'_>, project: i64, asked: Option<i64>) -> Written {
        self.project(out, project)?;
        self.categories(out, project)?;
        self.all(
            out,
            tag::OPTION,
            "SELECT p.id, p.title FROM project_asset_categories c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1 AND p.id <> ?2",
            params![asked, project],
        )
    }

    /// Those of `assets` that exist, of whatever project and present or not:
    /// the columns of a slide, then the project's title and whether it is
    /// archived. By project title, then filename.
    pub fn browse_named_assets(&self, out: &mut Snapshot<'_>, assets: &[i64]) -> Written {
        self.all(
            out,
            tag::ASSET,
            &format!(
                "SELECT {SLIDE_COLUMNS}, p.title, NOT ({ACTIVE_PROJECT}) FROM assets a JOIN projects p ON p.id = a.project_id \
                 WHERE a.id IN {EACH} ORDER BY p.title COLLATE NOCASE ASC, p.id ASC, a.filename COLLATE NOCASE ASC, \
                 a.relative_path COLLATE NOCASE ASC, a.id ASC"
            ),
            [list(assets)],
        )
    }

    /// What processing is asked to work on, in one snapshot: the project's
    /// record and categories, then, once each, those of `assets` that exist,
    /// of whatever project and present or not, and the project's present
    /// assets in `directories`, each a directory (empty for the project's own)
    /// and whether what is beneath its directories counts too. By filename.
    pub fn browse_processing_scope(&self, out: &mut Snapshot<'_>, project: i64, assets: &[i64], directories: &[(String, bool)]) -> Written {
        self.project(out, project)?;
        self.categories(out, project)?;
        // What is in a directory lies between its path with "/" and that with
        // the character after "/", so the index of the paths finds it: a
        // request may name many directories, and a project may have many
        // assets, but no asset is compared with each directory.
        let mut within: Vec<(String, Option<String>, bool)> = directories
            .iter()
            .map(|(path, beneath)| match path.as_str() {
                "" => (String::new(), None, *beneath),
                path => (format!("{path}/"), Some(format!("{path}0")), *beneath),
            })
            .collect();
        within.sort_unstable();
        within.dedup();
        self.all(
            out,
            tag::ASSET,
            &format!(
                "SELECT {PROCESSED_COLUMNS} FROM assets a WHERE a.id IN {EACH} OR a.id IN ( \
                 SELECT f.id FROM json_each(?) d CROSS JOIN assets f WHERE f.project_id = ? AND f.is_present = 1 \
                 AND f.relative_path >= d.value ->> 0 AND f.relative_path < COALESCE(d.value ->> 1, x'') \
                 AND (d.value ->> 2 OR instr(substr(f.relative_path, length(d.value ->> 0) + 1), '/') = 0)) \
                 ORDER BY a.filename COLLATE NOCASE ASC, a.id ASC"
            ),
            params![list(assets), list(&within), project],
        )
    }

    /// What is recorded where processing plans to write, in one snapshot: the
    /// project's assets at exactly `paths`, each with its output's provenance
    /// and whether the asset it was made from still exists; the generated
    /// files recorded there; and which of `assets` a published release has.
    pub fn browse_processing_destinations(&self, out: &mut Snapshot<'_>, project: i64, paths: &[String], assets: &[i64]) -> Written {
        self.all(
            out,
            tag::ASSET,
            &format!(
                "SELECT {PROCESSED_COLUMNS}, a.generated_output_provenance, \
                 EXISTS (SELECT 1 FROM assets s WHERE s.id = a.generated_source_asset_id) \
                 FROM assets a WHERE a.project_id = ? AND a.relative_path IN {EACH} ORDER BY a.id ASC"
            ),
            params![project, list(paths)],
        )?;
        self.all(
            out,
            tag::ARTIFACT,
            &format!(
                "SELECT id, project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes, \
                 output_provenance, created_at, updated_at FROM generated_artifacts \
                 WHERE project_id = ? AND relative_path IN {EACH} ORDER BY id ASC"
            ),
            params![project, list(paths)],
        )?;
        self.all(
            out,
            tag::PUBLISHED,
            &format!(
                "SELECT DISTINCT ra.asset_id FROM release_assets ra JOIN releases r ON r.id = ra.release_id JOIN assets a ON a.id = ra.asset_id \
                 WHERE a.project_id = ? AND ra.asset_id IN {EACH} AND r.published_date IS NOT NULL ORDER BY ra.asset_id ASC"
            ),
            params![project, list(assets)],
        )
    }

    /// One page of the project list, the head holding its total and that of
    /// every project. With `summaries`, each listed project's summary
    /// follows the list.
    pub fn browse_projects(&self, out: &mut Snapshot<'_>, query: &ProjectList, summaries: bool) -> Written {
        let conditions = list_conditions(query);
        let matching = conditions.sql();
        let total = self.count(&format!("SELECT COUNT(*) FROM projects WHERE {matching}"), conditions.params())?;
        let every = self.count("SELECT COUNT(*) FROM projects", [])?;
        out.numbers(tag::HEAD, &[total, every])?;
        if query.limit == 0 {
            return Ok(());
        }
        let column = match query.sort {
            ProjectSort::Updated => "updated_at",
            ProjectSort::Created => "created_at",
            ProjectSort::Title => "title COLLATE NOCASE",
        };
        let dir = direction(query.descending);
        let tie = if query.tie_break_by_id { format!(", id {dir}") } else { String::new() };
        let page = format!("FROM projects WHERE {matching} ORDER BY {column} {dir}{tie} LIMIT ? OFFSET ?");
        let values: Vec<Value> =
            conditions.params().cloned().chain([Value::Integer(query.limit), Value::Integer(query.offset)]).collect();
        self.all(out, tag::PROJECT, &format!("SELECT {PROJECT_COLUMNS} {page}"), params_from_iter(&values))?;
        if summaries {
            self.summaries(out, &format!("SELECT id {page}"), &values)?;
        }
        Ok(())
    }

    /// The Dashboard's project facts: the most recently updated active
    /// projects (the head holds their total and every active project's
    /// missing assets), the active projects by status, and the summaries of
    /// those listed and of `also`.
    pub fn browse_dashboard(&self, out: &mut Snapshot<'_>, limit: i64, also: &[i64]) -> Written {
        self.overview(out, limit)?;
        self.summaries(
            out,
            "SELECT id FROM (SELECT id FROM projects WHERE archived_at IS NULL AND status <> 'archived' ORDER BY updated_at DESC, id DESC LIMIT ?) \
             UNION SELECT value FROM json_each(?)",
            &[Value::Integer(limit), list(also)],
        )
    }

    /// [`Store::browse_dashboard`] without the summaries.
    pub(super) fn overview(&self, out: &mut Snapshot<'_>, limit: i64) -> Written {
        let missing = self.count(
            &format!("SELECT COUNT(*) FROM assets a JOIN projects p ON p.id = a.project_id WHERE a.is_present = 0 AND {ACTIVE_PROJECT}"),
            [],
        )?;
        let active = "FROM projects WHERE archived_at IS NULL AND status <> 'archived'";
        let total = self.count(&format!("SELECT COUNT(*) {active}"), [])?;
        out.numbers(tag::HEAD, &[total, missing])?;
        self.all(out, tag::STATUS, &format!("SELECT status, COUNT(*) {active} GROUP BY status"), [])?;
        self.all(out, tag::PROJECT, &format!("SELECT {PROJECT_COLUMNS} {active} ORDER BY updated_at DESC, id DESC LIMIT ?"), [limit])
    }

    /// One project (none when it does not exist) with its navigation counts,
    /// its summary and, if its directory's ownership is not established, what
    /// the page tells of that. All of it is what the database records: the
    /// project's storage is not looked at.
    pub fn browse_workspace(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.project(out, project)?;
        let subject = super::ownership::subject(&self.conn, project)?;
        if let Some(hint) = subject.and_then(|subject| subject.hint()) {
            self.all(out, tag::OWNERSHIP, "SELECT ?1", [hint])?;
        }
        self.navigation(out, project)?;
        self.summaries(out, "SELECT ?", &[Value::Integer(project)])
    }

    /// The summary of each project `ids` selects: its asset totals, then its
    /// primary image and tags.
    pub(super) fn summaries(&self, out: &mut Snapshot<'_>, ids: &str, values: &[Value]) -> Written {
        let mut totals = self.conn.prepare(
            "SELECT ?1, COUNT(*), COUNT(CASE WHEN is_present = 0 THEN 1 END) FROM assets WHERE project_id = ?1",
        )?;
        let mut primary = self.conn.prepare(&format!(
            "SELECT i.project_id, i.asset_id, i.provenance, {SLIDE_COLUMNS} FROM project_primary_images i \
             LEFT JOIN assets a ON a.id = i.asset_id WHERE i.project_id = ?"
        ))?;
        let mut tags = self.conn.prepare(
            "SELECT t.display_name FROM tags t JOIN project_tags pt ON pt.tag_id = t.id WHERE pt.project_id = ? \
             ORDER BY t.display_name COLLATE NOCASE ASC, t.normalized_name ASC, t.id ASC",
        )?;
        let mut statement = self.conn.prepare(ids)?;
        let mut selected = statement.query(params_from_iter(values))?;
        while let Some(row) = selected.next()? {
            let id: i64 = row.get(0)?;
            rows(out, tag::SUMMARY, &mut totals, [id])?;
            rows(out, tag::PRIMARY, &mut primary, [id])?;
            rows(out, tag::SUMMARY_TAG, &mut tags, [id])?;
        }
        Ok(())
    }

    /// Everything one release's asset management shows, in one snapshot: the
    /// release and its project, the project's categories and extensions, the
    /// complete saved membership in its order, the project's totals and,
    /// unless the release is read-only, one page (or all) of the assets that
    /// match and the assets `described`. A read-only release shows its saved
    /// assets only, so its members carry them and no page is read. Nothing
    /// but what exists: a missing release or project is no record.
    pub fn browse_managed_assets(&self, out: &mut Snapshot<'_>, query: &ManagedAssets) -> Written {
        let release = [query.release];
        let mut found = self.conn.prepare(
            "SELECT r.id, r.project_id, r.title, r.description, r.notes, r.planned_date, r.planned_time, r.published_date, \
             r.patreon_url, r.created_at, r.updated_at, r.archived_at, p.status, \
             COALESCE(r.published_date, '') <> '' OR COALESCE(r.archived_at, '') <> '' OR p.archived_at IS NOT NULL OR p.status = 'archived' \
             FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?",
        )?;
        let mut found = found.query(release)?;
        let Some(row) = found.next()? else { return Ok(()) };
        out.row(tag::RELEASE, row)?;
        let (project, read_only): (i64, bool) = (row.get(1)?, row.get(13)?);
        self.project(out, project)?;
        self.categories(out, project)?;
        self.project_extensions(out, project)?;
        let member = if read_only {
            "ra.asset_id, ra.role, ra.sort_order, a.is_present, a.category_id, a.relative_path, a.nested_path, a.filename, \
             a.extension, a.mime_type, a.size_bytes, a.modified_at, a.source_animated, a.source_generation, a.last_seen_at, a.missing_since"
        } else {
            "ra.asset_id, ra.role, ra.sort_order, a.is_present"
        };
        self.all(
            out,
            tag::MEMBER,
            &format!(
                "SELECT {member} FROM releases r JOIN release_assets ra ON ra.release_id = r.id \
                 JOIN assets a ON a.id = ra.asset_id AND a.project_id = r.project_id WHERE r.id = ? \
                 ORDER BY ra.sort_order ASC, ra.asset_id ASC"
            ),
            release,
        )?;
        self.all(
            out,
            tag::AGGREGATE,
            &format!(
                "SELECT a.category_id, COUNT(*), SUM(CASE WHEN a.is_present = 1 THEN 1 ELSE 0 END), \
                 SUM(CASE WHEN a.is_present = 1 AND ra.asset_id IS NULL THEN 1 ELSE 0 END) \
                 {MANAGED_FROM} WHERE r.id = ? GROUP BY a.category_id"
            ),
            release,
        )?;
        if read_only {
            return Ok(());
        }
        let conditions = managed_conditions(query, project);
        let matching = conditions.sql();
        let (total, candidates): (i64, i64) = self.conn.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(CASE WHEN ra.asset_id IS NULL THEN 1 ELSE 0 END), 0) {MANAGED_FROM} WHERE {matching}"
            ),
            params_from_iter(conditions.params()),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (page, pages, skipped) = query.paging.within(total);
        out.numbers(tag::HEAD, &[total, candidates, page, pages])?;
        let values: Vec<Value> = conditions
            .params()
            .cloned()
            .chain([Value::Integer(query.paging.size.unwrap_or(-1)), Value::Integer(skipped)])
            .collect();
        let shown = format!("{MANAGED_FROM} WHERE {matching} ORDER BY a.filename COLLATE NOCASE ASC, a.id ASC LIMIT ? OFFSET ?");
        self.all(out, tag::ASSET, &format!("SELECT {MANAGED_COLUMNS} {shown}"), params_from_iter(&values))?;
        if query.described.is_empty() {
            return Ok(());
        }
        let values: Vec<Value> = [Value::Integer(project), list(&query.described)].into_iter().chain(values).collect();
        self.all(
            out,
            tag::HYDRATED,
            &format!(
                "SELECT {MANAGED_COLUMNS} FROM assets a WHERE a.project_id = ? AND a.id IN {EACH} \
                 AND a.id NOT IN (SELECT a.id {shown}) ORDER BY a.filename COLLATE NOCASE ASC, a.id ASC"
            ),
            params_from_iter(&values),
        )
    }

    /// Projects by title for the asset picker, archived ones included.
    pub fn pick_projects(&self, out: &mut Snapshot<'_>, picking: &Picking) -> Written {
        let mut conditions = Conditions::default();
        if !picking.query.is_empty() {
            conditions.with("title COLLATE NOCASE LIKE ? ESCAPE '\\'", [containing(&picking.query)]);
        }
        after(&mut conditions, picking, "title", "id");
        self.all(
            out,
            tag::OPTION,
            &format!(
                "SELECT id, title, CASE WHEN archived_at IS NOT NULL OR status = 'archived' THEN 1 ELSE 0 END FROM projects \
                 WHERE {} ORDER BY title COLLATE NOCASE ASC, id ASC LIMIT {}",
                conditions.sql(),
                picking.limit.unwrap_or(-1)
            ),
            params_from_iter(conditions.params()),
        )
    }

    /// One project's assets by filename for the asset picker, missing ones
    /// included.
    pub fn pick_assets(&self, out: &mut Snapshot<'_>, project: i64, picking: &Picking) -> Written {
        let mut conditions = Conditions::default();
        conditions.with("a.project_id = ?", [Value::Integer(project)]);
        if !picking.query.is_empty() {
            conditions.with(
                "(a.filename COLLATE NOCASE LIKE ? ESCAPE '\\' OR a.relative_path COLLATE NOCASE LIKE ? ESCAPE '\\')",
                [containing(&picking.query), containing(&picking.query)],
            );
        }
        after(&mut conditions, picking, "a.filename", "a.id");
        self.all(
            out,
            tag::ASSET,
            &format!(
                "SELECT a.id, a.filename, a.relative_path, a.is_present FROM assets a WHERE {} \
                 ORDER BY a.filename COLLATE NOCASE ASC, a.id ASC LIMIT {}",
                conditions.sql(),
                picking.limit.unwrap_or(-1)
            ),
            params_from_iter(conditions.params()),
        )
    }
}

fn after(conditions: &mut Conditions, picking: &Picking, text: &str, id: &str) {
    if let Some(after) = &picking.after {
        conditions.with(
            format!("({text} COLLATE NOCASE > ? OR ({text} COLLATE NOCASE = ? AND {id} > ?))"),
            [Value::Text(after.text.clone()), Value::Text(after.text.clone()), Value::Integer(after.id)],
        );
    }
}

#[cfg(test)]
mod tests;
