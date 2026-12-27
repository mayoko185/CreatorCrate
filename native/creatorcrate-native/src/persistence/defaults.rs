//! The saved defaults of the application's pages: which options each page has
//! and which values may be saved for them ([`Page`]), the Global values
//! (`app_meta`), a project's own (`project_page_defaults`), which of the two
//! a project uses (`project_page_default_scopes`) and the generations that
//! fence competing writes of one page (`app_meta`).
//!
//! **Scope.** Only the stored scope row makes a project's own values the ones
//! it uses. Its option rows never do: they may stay, unused, while Global is
//! in effect, and activating a scope writes none of them. While a project's
//! own values are in effect, an option without a valid one is the Global one;
//! that is the reader's to resolve, and no row is ever written for it.
//!
//! **Values.** A value is checked against what the database holds in the
//! transaction that saves it: an option must be listed in its catalogue, a
//! tag, an extension or a category must exist. A value that later becomes
//! unavailable is kept, and is no longer valid when it is read.
//!
//! **Generations.** A fenced write states the generation it was prepared from
//! and is refused ([`CONFLICT`], with the current one) if the page's has
//! moved on. It advances in the writes' own transaction, also for a reset
//! that finds nothing to delete, so nothing prepared before it applies later.

use rusqlite::{OptionalExtension, params};

use super::PersistenceError;
use super::browsing::ACTIVE_PROJECT;
use super::category::management::MAX_SAFE_INTEGER;
use super::creation::{Catalogue, Decided, FieldMessage, Refusal};
use super::records::Write;
use super::tagging::PROJECT_NOT_FOUND;

/// Some of the submitted values cannot be saved: a field for each option.
pub const INVALID: &str = "PAGE_DEFAULTS_INVALID";
/// The page's defaults changed since the write was prepared: the field
/// `generation` tells the current generation in decimal.
pub const CONFLICT: &str = "DEFAULTS_GENERATION_CONFLICT";
/// The value that stands for no restriction.
const ALL: &str = "all";
/// The most options one page has.
pub const OPTIONS: usize = 9;

/// The values an option may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Allowed {
    /// These.
    Values(&'static [&'static str]),
    /// An option of the catalogue, as a project is given one.
    Option(Catalogue),
    /// The same as a filter: beside them everything, and every status's
    /// archived projects, which the catalogue need not list.
    Filter(Catalogue),
    /// A tag's id.
    Tag,
    /// The lower-cased extension of an asset, of an active project or of any.
    Extension { archived: bool },
    /// `uncategorized`, or the slug of an enabled default category.
    Category,
    /// None, or a subsystem something was logged for.
    Subsystem,
}

/// One option of a page.
#[derive(Debug)]
pub struct Definition {
    /// Its name in the application and in `project_page_defaults`.
    pub name: &'static str,
    /// Its page and name: how a refusal of several pages tells it.
    pub path: &'static str,
    /// Its Global value's key in `app_meta`.
    pub key: &'static str,
    allowed: Allowed,
    /// Its value when none was saved.
    fallback: &'static str,
    /// Whether it holds a selection: a JSON list of values, or everything.
    multi: bool,
}

const fn one(
    name: &'static str,
    path: &'static str,
    key: &'static str,
    allowed: &'static [&'static str],
    fallback: &'static str,
) -> Definition {
    Definition { name, path, key, allowed: Allowed::Values(allowed), fallback, multi: false }
}

const fn many(name: &'static str, path: &'static str, key: &'static str, allowed: Allowed) -> Definition {
    Definition { name, path, key, allowed, fallback: ALL, multi: true }
}

const VIEWS: &[&str] = &["grid", "list"];
const GRID_STYLES: &[&str] = &["uncropped", "cropped"];
const ORDERS: &[&str] = &["asc", "desc"];
const PAGE_SIZES: &[&str] = &["10", "25", "50", "100", "150", "200", "all"];

static PROJECTS: [Definition; 7] = [
    one("view", "projects.view", "page_defaults.projects.view", VIEWS, "grid"),
    one("gridStyle", "projects.gridStyle", "page_defaults.projects.grid_style", GRID_STYLES, "uncropped"),
    one("sort", "projects.sort", "page_defaults.projects.sort", &["updated", "created", "title"], "created"),
    one("order", "projects.order", "page_defaults.projects.order", ORDERS, "desc"),
    many("status", "projects.status", "page_defaults.projects.status", Allowed::Filter(Catalogue::Status)),
    many("projectType", "projects.projectType", "page_defaults.projects.project_type", Allowed::Filter(Catalogue::ProjectType)),
    many("tag", "projects.tag", "page_defaults.projects.tag", Allowed::Tag),
];
static RELEASES: [Definition; 2] = [
    one("sort", "releases.sort", "page_defaults.releases.sort", &["planned", "updated", "created", "title"], "planned"),
    one("order", "releases.order", "page_defaults.releases.order", ORDERS, "asc"),
];
static CALENDAR: [Definition; 3] = [
    one("view", "calendar.view", "page_defaults.calendar.view", VIEWS, "grid"),
    one("status", "calendar.status", "page_defaults.calendar.status", &["all", "planned", "published"], "all"),
    one("weekStart", "calendar.weekStart", "page_defaults.calendar.week_start", &["monday", "sunday"], "monday"),
];
static PROJECT_ASSETS: [Definition; 9] = [
    one("view", "projectAssets.view", "page_defaults.project_assets.view", VIEWS, "grid"),
    one("gridStyle", "projectAssets.gridStyle", "page_defaults.project_assets.grid_style", GRID_STYLES, "uncropped"),
    one("gridSize", "projectAssets.gridSize", "page_defaults.project_assets.grid_size", &["compact", "default", "large"], "default"),
    one("listSize", "projectAssets.listSize", "page_defaults.project_assets.list_size", &["compact", "large"], "large"),
    one(
        "sort",
        "projectAssets.sort",
        "page_defaults.project_assets.sort",
        &["filename", "modified", "size", "category"],
        "filename",
    ),
    one("order", "projectAssets.order", "page_defaults.project_assets.order", ORDERS, "asc"),
    one("pageSize", "projectAssets.pageSize", "page_defaults.project_assets.page_size", PAGE_SIZES, "25"),
    many("extension", "projectAssets.extension", "page_defaults.project_assets.extension", Allowed::Extension { archived: true }),
    many("tag", "projectAssets.tag", "page_defaults.project_assets.tag", Allowed::Tag),
];
static ASSET_VIEWER: [Definition; 9] = [
    one("view", "assetViewer.view", "page_defaults.asset_viewer.view", VIEWS, "grid"),
    one("gridStyle", "assetViewer.gridStyle", "page_defaults.asset_viewer.grid_style", GRID_STYLES, "uncropped"),
    one(
        "sort",
        "assetViewer.sort",
        "page_defaults.asset_viewer.sort",
        &["filename", "modified", "size", "category", "project"],
        "filename",
    ),
    one("order", "assetViewer.order", "page_defaults.asset_viewer.order", ORDERS, "asc"),
    one("pageSize", "assetViewer.pageSize", "page_defaults.asset_viewer.page_size", PAGE_SIZES, "25"),
    many("extension", "assetViewer.extension", "page_defaults.asset_viewer.extension", Allowed::Extension { archived: false }),
    many("category", "assetViewer.category", "page_defaults.asset_viewer.category", Allowed::Category),
    one("presence", "assetViewer.presence", "page_defaults.asset_viewer.presence", &["all", "present", "missing"], "all"),
    many("tag", "assetViewer.tag", "page_defaults.asset_viewer.tag", Allowed::Tag),
];
static NEW_PROJECT: [Definition; 2] = [
    Definition {
        name: "status",
        path: "new_project.status",
        key: "page_defaults.new_project.status",
        allowed: Allowed::Option(Catalogue::Status),
        fallback: "tbd",
        multi: false,
    },
    Definition {
        name: "projectType",
        path: "new_project.projectType",
        key: "page_defaults.new_project.project_type",
        allowed: Allowed::Option(Catalogue::ProjectType),
        fallback: "images",
        multi: false,
    },
];
static LOGS: [Definition; 7] = [
    one("level", "logs.level", "page_defaults.logs.level", &["", "debug", "info", "warn", "error", "fatal"], ""),
    one("kind", "logs.kind", "page_defaults.logs.kind", &["", "activity", "diagnostic"], ""),
    Definition {
        name: "subsystem",
        path: "logs.subsystem",
        key: "page_defaults.logs.subsystem",
        allowed: Allowed::Subsystem,
        fallback: "",
        multi: false,
    },
    one("time", "logs.time", "page_defaults.logs.time", &["", "hour", "day", "7d", "30d"], ""),
    one("pageSize", "logs.pageSize", "page_defaults.logs.page_size", &["25", "50", "75", "100"], "50"),
    one(
        "timezone",
        "logs.timezone",
        "page_defaults.logs.timezone",
        &["local", "UTC", "America/New_York", "America/Chicago", "America/Denver", "America/Los_Angeles"],
        "local",
    ),
    one("autoRefresh", "logs.autoRefresh", "page_defaults.logs.auto_refresh", &["enabled", "disabled"], "enabled"),
];
static BOOK_DETAIL: [Definition; 1] =
    [one("navigation", "bookDetail.navigation", "page_defaults.book_detail.navigation", &["expanded", "collapsed"], "collapsed")];

/// A page whose defaults are saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Projects,
    Releases,
    Calendar,
    ProjectAssets,
    AssetViewer,
    NewProject,
    Logs,
    BookDetail,
}

impl Page {
    pub const EVERY: [Page; 8] = [
        Page::Projects,
        Page::Releases,
        Page::Calendar,
        Page::ProjectAssets,
        Page::AssetViewer,
        Page::NewProject,
        Page::Logs,
        Page::BookDetail,
    ];

    /// Its name in the application and its key in the project tables.
    pub fn name(self) -> &'static str {
        match self {
            Page::Projects => "projects",
            Page::Releases => "releases",
            Page::Calendar => "calendar",
            Page::ProjectAssets => "projectAssets",
            Page::AssetViewer => "assetViewer",
            Page::NewProject => "new_project",
            Page::Logs => "logs",
            Page::BookDetail => "bookDetail",
        }
    }

    pub fn parse(name: &str) -> Option<Page> {
        Page::EVERY.into_iter().find(|page| page.name() == name)
    }

    pub fn definitions(self) -> &'static [Definition] {
        match self {
            Page::Projects => &PROJECTS,
            Page::Releases => &RELEASES,
            Page::Calendar => &CALENDAR,
            Page::ProjectAssets => &PROJECT_ASSETS,
            Page::AssetViewer => &ASSET_VIEWER,
            Page::NewProject => &NEW_PROJECT,
            Page::Logs => &LOGS,
            Page::BookDetail => &BOOK_DETAIL,
        }
    }

    /// The key of its generation in `app_meta`, apart from its values' own so
    /// that deleting them never deletes it. `None` for a page whose writes
    /// are not fenced.
    pub fn generation_key(self) -> Option<&'static str> {
        match self {
            Page::Projects => Some("page_defaults_generation.projects"),
            Page::Releases => Some("page_defaults_generation.releases"),
            Page::Calendar => Some("page_defaults_generation.calendar"),
            Page::AssetViewer => Some("page_defaults_generation.asset_viewer"),
            Page::ProjectAssets | Page::NewProject | Page::Logs | Page::BookDetail => None,
        }
    }

    /// Whether a project may have defaults of its own for it.
    pub fn scoped(self) -> bool {
        self == Page::ProjectAssets
    }
}

/// A submitted value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submitted {
    One(String),
    Many(Vec<String>),
    /// Of a form no option has.
    Unusable,
}

/// The values submitted for one page, in its definitions' order: `None` for
/// an option that was not submitted.
pub type Values = Vec<Option<Submitted>>;

/// Whose values a write is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }

    pub fn parse(name: &str) -> Option<Scope> {
        [Scope::Global, Scope::Project].into_iter().find(|scope| scope.name() == name)
    }

    fn stored(name: Option<&str>) -> Scope {
        name.and_then(Scope::parse).unwrap_or(Scope::Global)
    }
}

/// What saving a page's defaults did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The page's generation now, if its writes are fenced.
    pub generation: Option<i64>,
    /// How many options now have another value than they had.
    pub changed: i64,
}

/// What a reset did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reset {
    pub generation: Option<i64>,
    /// The options that had a saved value.
    pub deleted: Vec<&'static str>,
    /// Whether anything was deleted or changed at all.
    pub changed: bool,
    /// For a project: the scope that was in effect.
    pub previous: Option<Scope>,
}

/// What activating a scope did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activated {
    pub previous: Scope,
    pub active: Scope,
}

/// A canonical positive decimal, as an id is written.
fn id(text: &str) -> Option<i64> {
    let canonical = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    text.parse::<i64>().ok().filter(|id| canonical && (1..=MAX_SAFE_INTEGER).contains(id))
}

impl Write<'_> {
    pub(super) fn meta(&self, key: &str) -> Result<Option<String>, PersistenceError> {
        Ok(self.conn.prepare("SELECT value FROM app_meta WHERE key = ?1")?.query_row([key], |row| row.get(0)).optional()?)
    }

    pub(super) fn set_meta(&self, key: &str, value: &str) -> Result<(), PersistenceError> {
        self.conn
            .prepare("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value")?
            .execute(params![key, value])?;
        Ok(())
    }

    /// Stores `value` under `key`; whether it is another than the stored one,
    /// or than `fallback` where none is stored.
    pub(super) fn change_meta(&self, key: &str, value: &str, fallback: Option<&str>) -> Result<bool, PersistenceError> {
        let previous = self.meta(key)?;
        let changed = previous.as_deref().or(fallback) != Some(value);
        self.set_meta(key, value)?;
        Ok(changed)
    }

    fn found(&self, sql: &str, value: &dyn rusqlite::ToSql) -> Result<bool, PersistenceError> {
        Ok(self.conn.prepare(sql)?.query_row([value], |_| Ok(())).optional()?.is_some())
    }

    fn allows(&self, definition: &Definition, value: &str) -> Result<bool, PersistenceError> {
        let listed = |catalogue: Catalogue| Ok::<_, PersistenceError>(super::options::entry(self.conn, catalogue, value)?.is_some());
        match definition.allowed {
            Allowed::Values(values) => Ok(values.contains(&value)),
            Allowed::Option(catalogue) => listed(catalogue),
            Allowed::Filter(Catalogue::Status) if value == super::options::ARCHIVED => Ok(true),
            Allowed::Filter(catalogue) => listed(catalogue),
            Allowed::Tag => match id(value) {
                Some(id) => self.found("SELECT 1 FROM tags WHERE id = ?1", &id),
                None => Ok(false),
            },
            Allowed::Extension { .. } if value.is_empty() => Ok(false),
            Allowed::Extension { archived: true } => self.found("SELECT 1 FROM assets WHERE LOWER(extension) = ?1 LIMIT 1", &value),
            Allowed::Extension { archived: false } => self.found(
                &format!(
                    "SELECT 1 FROM assets a JOIN projects p ON p.id = a.project_id
                     WHERE LOWER(a.extension) = ?1 AND {ACTIVE_PROJECT} LIMIT 1"
                ),
                &value,
            ),
            Allowed::Category if value == "uncategorized" => Ok(true),
            Allowed::Category => {
                self.found("SELECT 1 FROM asset_category_defaults WHERE directory_slug = ?1 COLLATE BINARY AND enabled = 1", &value)
            }
            Allowed::Subsystem if value.is_empty() => Ok(true),
            Allowed::Subsystem => self.found("SELECT 1 FROM application_logs WHERE subsystem = ?1 LIMIT 1", &value),
        }
    }

    /// `submitted` as it is stored, or `None` where the option cannot have it.
    /// One value of a selection is the selection of it.
    fn normalized(&self, definition: &Definition, submitted: &Submitted) -> Result<Option<String>, PersistenceError> {
        let values = match (submitted, definition.multi) {
            (Submitted::One(value), false) => return Ok(self.allows(definition, value)?.then(|| value.clone())),
            (Submitted::One(value), true) => std::slice::from_ref(value),
            (Submitted::Many(values), true) => values.as_slice(),
            _ => return Ok(None),
        };
        let mut selected: Vec<&str> = Vec::with_capacity(values.len());
        for value in values {
            if !selected.contains(&value.as_str()) {
                selected.push(value);
            }
        }
        if selected == [ALL] {
            return Ok(Some(ALL.to_owned()));
        }
        if selected.is_empty() || selected.contains(&ALL) {
            return Ok(None);
        }
        for value in &selected {
            self.check_interrupted()?;
            if !self.allows(definition, value)? {
                return Ok(None);
            }
        }
        // As the application's `JSON.stringify` writes a list of strings.
        Ok(Some(serde_json::Value::from(selected).to_string()))
    }

    /// The Global value of an option that holds one: the saved one while it is
    /// valid, and otherwise the option's fallback.
    fn effective(&self, definition: &Definition) -> Result<String, PersistenceError> {
        Ok(match self.meta(definition.key)? {
            Some(stored) if self.allows(definition, &stored)? => stored,
            _ => definition.fallback.to_owned(),
        })
    }

    /// What is stored for each option of `page`, or a message for each that
    /// cannot have what was submitted. An option that was not submitted keeps
    /// the value in effect if `partial`, and otherwise cannot have none.
    pub(super) fn checked(&self, page: Page, values: &Values, partial: bool) -> Result<Decided<Vec<String>>, PersistenceError> {
        let mut checked = Vec::with_capacity(page.definitions().len());
        let mut refusal = Refusal::code(INVALID);
        for (definition, submitted) in page.definitions().iter().zip(values) {
            let value = match submitted {
                Some(submitted) => self.normalized(definition, submitted)?,
                None if partial => {
                    let effective = self.effective(definition)?;
                    self.allows(definition, &effective)?.then_some(effective)
                }
                None => None,
            };
            match value {
                Some(value) => checked.push(value),
                None => refusal.fields.push(FieldMessage { field: definition.path, message: "This value is not supported.".to_owned() }),
            }
        }
        Ok(if refusal.fields.is_empty() { Ok(checked) } else { Err(refusal) })
    }

    fn page_generation(&self, key: &str) -> Result<i64, PersistenceError> {
        let Some(stored) = self.meta(key)? else { return Ok(0) };
        let canonical = stored == "0" || id(&stored).is_some();
        stored
            .parse::<i64>()
            .ok()
            .filter(|_| canonical)
            .ok_or_else(|| PersistenceError::Conflict(format!("the generation \"{key}\" is not a non-negative integer")))
    }

    /// Advances the generation of `page` from `expected`, or refuses.
    fn fence(&self, page: Page, expected: Option<i64>) -> Result<Decided<Option<i64>>, PersistenceError> {
        let Some(key) = page.generation_key() else { return Ok(Ok(None)) };
        let current = self.page_generation(key)?;
        if expected != Some(current) {
            return Ok(Err(Refusal::field(CONFLICT, "generation", current.to_string())));
        }
        self.set_meta(key, &(current + 1).to_string())?;
        Ok(Ok(Some(current + 1)))
    }

    /// Advances the generation of a page whose defaults are written without
    /// stating one, so that no write prepared before it applies afterwards.
    pub(super) fn outdate(&self, page: Page) -> Result<(), PersistenceError> {
        if let Some(key) = page.generation_key() {
            self.set_meta(key, &(self.page_generation(key)? + 1).to_string())?;
        }
        Ok(())
    }

    /// Stores the Global `values` of `page`; how many are others than before.
    pub(super) fn store_page(&self, page: Page, values: &[String]) -> Result<i64, PersistenceError> {
        let mut changed = 0;
        for (definition, value) in page.definitions().iter().zip(values) {
            changed += i64::from(self.change_meta(definition.key, value, Some(definition.fallback))?);
        }
        Ok(changed)
    }

    fn stored_scope(&self, page: Page, project: i64) -> Result<Option<String>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT active_scope FROM project_page_default_scopes WHERE project_id = ?1 AND page_key = ?2",
                params![project, page.name()],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn store_scope(&self, page: Page, project: i64, scope: Scope) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO project_page_default_scopes (project_id, page_key, active_scope) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id, page_key) DO UPDATE SET active_scope = excluded.active_scope, updated_at = datetime('now')",
            params![project, page.name(), scope.name()],
        )?;
        Ok(())
    }

    /// Saves every option of `page`: a page whose writes are fenced only from
    /// the generation `expected`. With `scoped`, the values are the Global ones
    /// or that project's own, and are from now on the ones it uses.
    pub fn save_page_defaults(
        &self,
        page: Page,
        values: &Values,
        expected: Option<i64>,
        scoped: Option<(i64, Scope)>,
    ) -> Result<Decided<Saved>, PersistenceError> {
        if let Some((project, _)) = scoped
            && !self.project_exists(project)?
        {
            return Ok(Err(Refusal::code(PROJECT_NOT_FOUND)));
        }
        let checked = match self.checked(page, values, false)? {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let generation = match self.fence(page, expected)? {
            Ok(generation) => generation,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let changed = match scoped {
            Some((project, Scope::Project)) => self.store_project_page(page, project, &checked)?,
            _ => self.store_page(page, &checked)?,
        };
        if let Some((project, scope)) = scoped {
            self.store_scope(page, project, scope)?;
        }
        Ok(Ok(Saved { generation, changed }))
    }

    fn store_project_page(&self, page: Page, project: i64, values: &[String]) -> Result<i64, PersistenceError> {
        let mut stored =
            self.conn.prepare("SELECT value FROM project_page_defaults WHERE project_id = ?1 AND page_key = ?2 AND option_key = ?3")?;
        let mut store = self.conn.prepare(
            "INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(project_id, page_key, option_key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')",
        )?;
        let mut changed = 0;
        for (definition, value) in page.definitions().iter().zip(values) {
            let same = stored
                .query_row(params![project, page.name(), definition.name], |row| Ok(row.get_ref(0)?.as_str()? == value))
                .optional()?;
            changed += i64::from(same != Some(true));
            store.execute(params![project, page.name(), definition.name, value])?;
        }
        Ok(changed)
    }

    /// Makes the Global defaults, or its own, the ones `project` uses for
    /// `page`. Writes no value, and nothing at all if they already are.
    pub fn activate_page_scope(&self, page: Page, project: i64, scope: Scope) -> Result<Decided<Activated>, PersistenceError> {
        if !self.project_exists(project)? {
            return Ok(Err(Refusal::code(PROJECT_NOT_FOUND)));
        }
        let previous = Scope::stored(self.stored_scope(page, project)?.as_deref());
        if previous != scope {
            self.store_scope(page, project, scope)?;
        }
        Ok(Ok(Activated { previous, active: scope }))
    }

    /// Deletes the saved Global values of `page`, a page whose writes are
    /// fenced only from the generation `expected`. No project's own values or
    /// scope change.
    pub fn reset_page_defaults(&self, page: Page, expected: Option<i64>) -> Result<Decided<Reset>, PersistenceError> {
        let generation = match self.fence(page, expected)? {
            Ok(generation) => generation,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let mut delete = self.conn.prepare("DELETE FROM app_meta WHERE key = ?1")?;
        let mut deleted = Vec::with_capacity(OPTIONS);
        for definition in page.definitions() {
            if delete.execute([definition.key])? > 0 {
                deleted.push(definition.name);
            }
        }
        Ok(Ok(Reset { generation, changed: !deleted.is_empty(), deleted, previous: None }))
    }

    /// Deletes the values `project` has of its own for `page` and has it use
    /// the Global ones. Neither those nor another project's change.
    pub fn reset_project_page_defaults(&self, page: Page, project: i64) -> Result<Decided<Reset>, PersistenceError> {
        if !self.project_exists(project)? {
            return Ok(Err(Refusal::code(PROJECT_NOT_FOUND)));
        }
        let mut deleted = Vec::with_capacity(OPTIONS);
        let mut stored =
            self.conn.prepare("SELECT 1 FROM project_page_defaults WHERE project_id = ?1 AND page_key = ?2 AND option_key = ?3")?;
        for definition in page.definitions() {
            if stored.exists(params![project, page.name(), definition.name])? {
                deleted.push(definition.name);
            }
        }
        deleted.sort_unstable();
        let rows = self
            .conn
            .execute("DELETE FROM project_page_defaults WHERE project_id = ?1 AND page_key = ?2", params![project, page.name()])?;
        let scope = self.stored_scope(page, project)?;
        // Without a row Global is in effect already.
        if scope.as_deref().is_some_and(|scope| scope != Scope::Global.name()) {
            self.store_scope(page, project, Scope::Global)?;
        }
        let previous = Scope::stored(scope.as_deref());
        Ok(Ok(Reset { generation: None, deleted, changed: rows > 0 || previous != Scope::Global, previous: Some(previous) }))
    }
}

/// The options of the log's page in effect, in the order of its definitions:
/// what `asked` gives where the option can have it, and otherwise the saved
/// value, or the fallback while that is none or no longer possible.
/// `subsystems` are those the page offers.
pub(super) fn logs_in_effect<'a, const N: usize>(
    conn: &rusqlite::Connection,
    asked: impl Fn(&str) -> Option<&'a str>,
    subsystems: &[String],
) -> rusqlite::Result<[String; N]> {
    let mut options = [const { String::new() }; N];
    // No longer than any value an option can have.
    let mut stored = conn.prepare("SELECT value FROM app_meta WHERE key = ?1 AND length(CAST(value AS BLOB)) <= 64")?;
    for (option, definition) in options.iter_mut().zip(Page::Logs.definitions()) {
        let allowed = |value: &str| match definition.allowed {
            Allowed::Values(values) => values.contains(&value),
            _ => value.is_empty() || subsystems.iter().any(|name| name == value),
        };
        *option = match asked(definition.name).filter(|value| allowed(value)) {
            Some(value) => value.to_owned(),
            None => stored
                .query_row([definition.key], |row| row.get::<_, String>(0))
                .optional()?
                .filter(|value| allowed(value))
                .unwrap_or_else(|| definition.fallback.to_owned()),
        };
    }
    Ok(options)
}

#[cfg(test)]
mod tests;
