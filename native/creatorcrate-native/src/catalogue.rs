//! The catalogue reads a client asks for (`catalogue_projects`,
//! `catalogue_assets`, `catalogue_library`, `catalogue_release`,
//! `catalogue_picker`, `catalogue_tags`, `catalogue_options`,
//! `catalogue_settings`, `catalogue_processing`, `catalogue_books`,
//! `catalogue_notes`, `catalogue_book_export` and `catalogue_releases`): each names one of its
//! kind's reads (`"read"`), what it is about (`"subject"`) and its typed query
//! (`"query"`), which are decoded and bounded here and answered by
//! `crate::persistence::browsing`, `tagging`, `options`, `settings`,
//! `presets`, `watermarks`, `books`, `previews`, `covers`, `primary_images`, `notes`,
//! `transfer`, `releases`, `notifications` and `logs`.
//! No request carries SQL, a column or an order other than those named here.
//!
//! **Subject.** `project:<id>`, `release:<id>`, `asset:<id>`, `tag:<id>`,
//! `preset:<id>`, `watermark:<id>`, `book:<id>`, `chapter:<id>` or
//! `note:<id>`, in canonical decimal, or absent for the reads about no one of them. With the
//! read's name it is what the request's own authorization is bound to
//! (`crate::authentication::admission::Target::Catalogue`).
//!
//! **Delivery.** Every read but `asset_presence`, whose answer is one flag,
//! is a paged read (`crate::reads`): its complete result is one database
//! snapshot, delivered to the read's owner only.
//!
//! **Deleted Pages** are told only to whom deleted them ([`DeletedPages`]);
//! to anyone else there are none.

use serde_json::{Map, Value, json};

use crate::persistence::browsing::{
    After, Category, Filters, LibraryAssets, ManagedAssets, Order, Paging, Picking, Presence, ProjectAssets, ProjectList,
    ProjectSort, Scope, Sort, Usage,
};
use crate::jobs::DeletedPagesOwner;
use crate::persistence::creation::{Catalogue, operation_id};
use crate::persistence::notes::{Container, Listed, undo};
use crate::persistence::releases::browse::{Days, ReleaseList, Schedule, Sort as ReleaseSort};
use crate::persistence::notifications::schedule::valid_zone;
use crate::persistence::{logs, now_ms, releases, transfer};
use crate::presets::Type;
use crate::reads::{PagedRead, Read};

/// The request types, each an action of its own.
pub const REQUESTS: [&str; 13] = [
    "catalogue_projects",
    "catalogue_assets",
    "catalogue_library",
    "catalogue_release",
    "catalogue_picker",
    "catalogue_tags",
    "catalogue_options",
    "catalogue_settings",
    "catalogue_processing",
    "catalogue_books",
    "catalogue_notes",
    "catalogue_book_export",
    "catalogue_releases",
];
/// What a catalogue read is answered with when the database cannot be read.
pub const READ_FAILED: &str = "catalogue_unavailable";
/// The most rows of one numbered page, and of one picker page.
const PAGE_LIMIT: i64 = 1000;
/// The most operations one read tells the presets of.
const OPERATIONS: usize = crate::persistence::creation::PAGE_LIMIT as usize;
/// The largest integer a client's number holds exactly.
const MAX_INTEGER: i64 = (1 << 53) - 1;

type Refusal = (&'static str, String);

fn malformed(message: impl Into<String>) -> Refusal {
    ("malformed_message", message.into())
}

/// Whose deleted Pages a request may be told of.
#[derive(Clone, Copy)]
pub enum DeletedPages {
    /// Only the requester's, as its own authority derived it, if it can have
    /// any.
    Of(Option<DeletedPagesOwner>),
    /// In a composition without an authentication owner, those of the owner
    /// the request names.
    AsNamed,
}

impl DeletedPages {
    fn admits(self, owner_key: &str) -> bool {
        match self {
            DeletedPages::Of(owner) => owner.is_some_and(|owner| owner.is(owner_key)),
            DeletedPages::AsNamed => true,
        }
    }
}

/// What a request asks the read service for.
pub enum Asked {
    Paged(PagedRead),
    /// An answer that is always one small value.
    Small(Read),
}

/// The members of one query, each taken by the read that knows it.
struct Query<'a> {
    kind: &'a str,
    members: &'a Map<String, Value>,
}

impl<'a> Query<'a> {
    fn refuse(&self, name: &str, wanted: &str) -> Refusal {
        malformed(format!("the query of \"{}\" requires {wanted} \"{name}\"", self.kind))
    }

    /// Refuses a member no read of this shape knows, so that a client and
    /// this worker never disagree about what was asked.
    fn only(&self, known: &[&str]) -> Result<(), Refusal> {
        match self.members.keys().find(|name| !known.contains(&name.as_str())) {
            None => Ok(()),
            Some(name) => Err(malformed(format!(
                "the query of \"{}\" has an unknown member {:?}",
                self.kind,
                crate::specification::shown(name)
            ))),
        }
    }

    fn present(&self, name: &str) -> Option<&'a Value> {
        self.members.get(name).filter(|value| !value.is_null())
    }

    fn text(&self, name: &str) -> Result<Option<String>, Refusal> {
        match self.present(name) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(self.refuse(name, "a string or null")),
        }
    }

    fn integer(&self, name: &str, least: i64, most: i64) -> Result<Option<i64>, Refusal> {
        match self.present(name) {
            None => Ok(None),
            Some(value) => value
                .as_i64()
                .filter(|number| (least..=most).contains(number))
                .map(Some)
                .ok_or_else(|| self.refuse(name, &format!("an integer from {least} to {most} or null"))),
        }
    }

    fn id(&self, name: &str) -> Result<i64, Refusal> {
        self.integer(name, 1, MAX_INTEGER)?.ok_or_else(|| self.refuse(name, "a positive integer"))
    }

    fn flag(&self, name: &str) -> Result<bool, Refusal> {
        match self.present(name) {
            None => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(_) => Err(self.refuse(name, "a boolean")),
        }
    }

    fn list<T>(&self, name: &str, wanted: &str, item: impl Fn(&Value) -> Option<T>) -> Result<Option<Vec<T>>, Refusal> {
        match self.present(name) {
            None => Ok(None),
            Some(Value::Array(items)) => {
                items.iter().map(item).collect::<Option<Vec<T>>>().map(Some).ok_or_else(|| self.refuse(name, wanted))
            }
            Some(_) => Err(self.refuse(name, wanted)),
        }
    }

    fn ids(&self, name: &str) -> Result<Option<Vec<i64>>, Refusal> {
        self.list(name, "a list of positive integers", |item| item.as_i64().filter(|id| (1..=MAX_INTEGER).contains(id)))
    }

    fn texts(&self, name: &str) -> Result<Option<Vec<String>>, Refusal> {
        self.list(name, "a list of strings", |item| item.as_str().map(str::to_owned))
    }

    /// One of `choices`, the first when absent.
    fn choice<T: Copy>(&self, name: &str, choices: &[(&str, T)]) -> Result<T, Refusal> {
        let Some(value) = self.present(name) else { return Ok(choices[0].1) };
        value
            .as_str()
            .and_then(|text| choices.iter().find(|(known, _)| *known == text))
            .map(|(_, choice)| *choice)
            .ok_or_else(|| self.refuse(name, "a known"))
    }

    fn descending(&self) -> Result<bool, Refusal> {
        self.choice("order", &[("asc", false), ("desc", true)])
    }

    fn order(&self, across_projects: bool) -> Result<Order, Refusal> {
        const SORTS: [(&str, Sort); 5] = [
            ("filename", Sort::Filename),
            ("modified", Sort::Modified),
            ("size", Sort::Size),
            ("category", Sort::Category),
            ("project", Sort::Project),
        ];
        let known = if across_projects { &SORTS[..] } else { &SORTS[..4] };
        Ok(Order { sort: self.choice("sort", known)?, descending: self.descending()? })
    }

    /// `"page_size"` null or absent asks for every row at once.
    fn paging(&self) -> Result<Paging, Refusal> {
        Ok(Paging {
            page: self.integer("page", 1, MAX_INTEGER)?.unwrap_or(1),
            size: self.integer("page_size", 1, PAGE_LIMIT)?,
        })
    }

    fn filters(&self) -> Result<Filters, Refusal> {
        Ok(Filters {
            search: self.text("search")?.filter(|search| !search.is_empty()),
            extensions: self.texts("extensions")?.unwrap_or_default(),
            presence: self.choice(
                "presence",
                &[("all", Presence::All), ("present", Presence::Present), ("missing", Presence::Missing)],
            )?,
            usage: self.choice("usage", &[("all", Usage::All), ("used", Usage::Used), ("unused", Usage::Unused)])?,
            tags: self.ids("tags")?.unwrap_or_default(),
        })
    }

    /// A calendar day, `YYYY-MM-DD`.
    fn day(&self, name: &str) -> Result<String, Refusal> {
        self.text(name)?.filter(|day| releases::date(day)).ok_or_else(|| self.refuse(name, "a day (YYYY-MM-DD) as"))
    }

    fn limit(&self, name: &str) -> Result<i64, Refusal> {
        self.integer(name, 0, PAGE_LIMIT)?.ok_or_else(|| self.refuse(name, "an integer"))
    }

    fn scope(&self) -> Result<Scope, Refusal> {
        Ok(Scope { projects: self.ids("projects")?, types: self.texts("types")? })
    }

    fn project_assets(&self, project: i64) -> Result<ProjectAssets, Refusal> {
        let category = match self.present("category") {
            None => Category::All,
            Some(Value::String(name)) if name == "uncategorized" => Category::Uncategorized,
            Some(_) => Category::Id(self.id("category")?),
        };
        Ok(ProjectAssets { project, filters: self.filters()?, category, order: self.order(false)? })
    }

    fn picking(&self) -> Result<Picking, Refusal> {
        let after = match (self.text("after_text")?, self.integer("after_id", 1, MAX_INTEGER)?) {
            (None, None) => None,
            (Some(text), Some(id)) => Some(After { text, id }),
            _ => return Err(self.refuse("after_id", "both or neither of \"after_text\" and")),
        };
        Ok(Picking { query: self.text("query")?.unwrap_or_default(), after, limit: self.integer("limit", 1, PAGE_LIMIT)? })
    }
}

const FILTERS: [&str; 7] = ["search", "extensions", "presence", "usage", "tags", "sort", "order"];

fn with<'a>(more: &[&'a str]) -> Vec<&'a str> {
    FILTERS.iter().chain(more).copied().collect()
}

/// The read's name and its subject as the request names them: what its
/// authorization is bound to.
pub fn named(request: &Map<String, Value>) -> Result<(&str, Option<&str>), String> {
    let read = request.get("read").and_then(Value::as_str).ok_or("a catalogue read names its \"read\" as a string")?;
    let subject = match request.get("subject") {
        None => None,
        Some(Value::String(subject)) => Some(subject.as_str()),
        Some(_) => return Err("a catalogue read names its \"subject\" as a string".to_owned()),
    };
    Ok((read, subject))
}

/// The id a subject of `kind` names, in the one form it is written in.
fn subject_id(subject: Option<&str>, kind: &str) -> Result<i64, Refusal> {
    subject
        .and_then(|subject| subject.strip_prefix(kind)?.strip_prefix(':'))
        .and_then(crate::protocol::owners::parse_decimal)
        .and_then(|id| i64::try_from(id).ok())
        .filter(|id| (1..=MAX_INTEGER).contains(id))
        .ok_or_else(|| malformed(format!("this catalogue read's \"subject\" is \"{kind}:<id>\"")))
}

/// The project whose ownership the catalogue request of type `kind` asks to look
/// at (`crate::ownership::recovery`), if it asks for that: the one read here
/// that is of a project's storage, so it is served apart from every other.
pub fn ownership_inspected(kind: &str, request: &Map<String, Value>) -> Result<Option<i64>, Refusal> {
    let (name, subject) = named(request).map_err(malformed)?;
    if (kind, name) != ("catalogue_projects", crate::ownership::recovery::READ) {
        return Ok(None);
    }
    if request.get("query").is_some_and(|query| !query.as_object().is_some_and(Map::is_empty)) {
        return Err(malformed(format!("the query of \"{name}\" is an empty object")));
    }
    subject_id(subject, "project").map(Some)
}

/// What the catalogue request of type `kind` asks for.
pub fn read(kind: &str, request: &Map<String, Value>, deleted: DeletedPages) -> Result<Asked, Refusal> {
    let (name, subject) = named(request).map_err(malformed)?;
    let empty = Map::new();
    let members = match request.get("query") {
        None => &empty,
        Some(Value::Object(members)) => members,
        Some(_) => return Err(malformed("a catalogue read's \"query\" is an object")),
    };
    let query = Query { kind: name, members };
    let project = || subject_id(subject, "project");
    let note = || subject_id(subject, "note");
    // What a Page is in, named by the subject as either.
    let container = || match subject.is_some_and(|subject| subject.starts_with("chapter:")) {
        true => subject_id(subject, "chapter").map(Container::Chapter),
        false => subject_id(subject, "book").map(Container::Book),
    };
    let identity = |name: &str| {
        query.text(name)?.filter(|text| undo::identity(text)).ok_or_else(|| query.refuse(name, "64 lowercase hexadecimal digits as"))
    };
    let operations = || {
        let operations = query.texts("operations")?.unwrap_or_default();
        if operations.len() > OPERATIONS || !operations.iter().all(|id| operation_id(id)) {
            return Err(query.refuse("operations", "at most 50 operation ids as"));
        }
        Ok(operations)
    };
    let filters = || {
        Ok::<_, Refusal>(logs::Asked {
            level: query.text("level")?,
            kind: query.text("kind")?,
            subsystem: query.text("subsystem")?,
            time: query.text("time")?,
            ..logs::Asked::default()
        })
    };
    let everywhere = || match subject {
        None => Ok(()),
        Some(_) => Err(malformed(format!("\"{name}\" names no \"subject\""))),
    };
    let paged: PagedRead = match (kind, name) {
        ("catalogue_projects", "list") => {
            everywhere()?;
            query.only(&[
                "statuses", "types", "search", "tags", "projects", "include_archived", "sort", "order", "tie_break_by_id",
                "limit", "offset", "summaries",
            ])?;
            let list = ProjectList {
                statuses: query.texts("statuses")?.unwrap_or_default(),
                types: query.texts("types")?.unwrap_or_default(),
                search: query.text("search")?.filter(|search| !search.is_empty()),
                tags: query.ids("tags")?.unwrap_or_default(),
                projects: query.ids("projects")?,
                include_archived: query.flag("include_archived")?,
                sort: query.choice(
                    "sort",
                    &[("updated", ProjectSort::Updated), ("created", ProjectSort::Created), ("title", ProjectSort::Title)],
                )?,
                descending: query.descending()?,
                tie_break_by_id: query.flag("tie_break_by_id")?,
                limit: query.integer("limit", 0, MAX_INTEGER)?.unwrap_or(25),
                offset: query.integer("offset", 0, MAX_INTEGER)?.unwrap_or(0),
            };
            let summaries = query.flag("summaries")?;
            Box::new(move |store, out| store.browse_projects(out, &list, summaries))
        }
        ("catalogue_projects", "dashboard") => {
            everywhere()?;
            query.only(&["limit", "also"])?;
            let limit = query.integer("limit", 0, PAGE_LIMIT)?.unwrap_or(25);
            let also = query.ids("also")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_dashboard(out, limit, &also))
        }
        ("catalogue_projects", "project") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_project_record(out, project))
        }
        ("catalogue_projects", "categories") => {
            let project = project()?;
            query.only(&["category"])?;
            let asked = query.integer("category", 1, MAX_INTEGER)?;
            Box::new(move |store, out| store.browse_project_categories(out, project, asked))
        }
        ("catalogue_projects", "primary_image") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_primary_image(out, project))
        }
        ("catalogue_projects", "workspace") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_workspace(out, project))
        }
        ("catalogue_projects", "options") => {
            everywhere()?;
            query.only(&["selected"])?;
            let selected = query.ids("selected")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_project_options(out, &selected))
        }
        ("catalogue_projects", "calendar_options") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_calendar_projects(out))
        }
        ("catalogue_assets", "context") => {
            let project = project()?;
            query.only(&["extensions"])?;
            let requested = query.texts("extensions")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_project(out, project, &requested))
        }
        ("catalogue_assets", "page") => {
            let project = project()?;
            query.only(&with(&["category", "page", "page_size", "slideshow"]))?;
            let assets = query.project_assets(project)?;
            let (paging, slideshow) = (query.paging()?, query.flag("slideshow")?);
            Box::new(move |store, out| store.browse_project_assets(out, &assets, paging, slideshow))
        }
        ("catalogue_assets", "asset") => {
            let project = project()?;
            query.only(&with(&["category", "asset"]))?;
            let (assets, asset) = (query.project_assets(project)?, query.id("asset")?);
            Box::new(move |store, out| store.browse_project_asset(out, &assets, asset))
        }
        ("catalogue_assets", "category") => {
            let project = project()?;
            query.only(&["category", "sort", "order"])?;
            let (category, order) = (query.id("category")?, query.order(false)?);
            Box::new(move |store, out| store.browse_category(out, project, category, order))
        }
        ("catalogue_assets", "ids") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_asset_ids(out, project))
        }
        ("catalogue_assets", "named") => {
            everywhere()?;
            query.only(&["assets"])?;
            let assets = query.ids("assets")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_named_assets(out, &assets))
        }
        ("catalogue_assets", "processing_scope") => {
            let project = project()?;
            query.only(&["assets", "directories"])?;
            let assets = query.ids("assets")?.unwrap_or_default();
            let directory = |item: &Value| match item.as_array()?.as_slice() {
                [Value::String(path), Value::Bool(beneath)] => Some((path.clone(), *beneath)),
                _ => None,
            };
            let directories = query
                .list("directories", "a list of directories, each with whether what is beneath it counts too, as", directory)?
                .unwrap_or_default();
            Box::new(move |store, out| store.browse_processing_scope(out, project, &assets, &directories))
        }
        ("catalogue_assets", "processing_destinations") => {
            let project = project()?;
            query.only(&["paths", "assets"])?;
            let (paths, assets) = (query.texts("paths")?.unwrap_or_default(), query.ids("assets")?.unwrap_or_default());
            Box::new(move |store, out| store.browse_processing_destinations(out, project, &paths, &assets))
        }
        ("catalogue_assets", "asset_presence") => {
            let project = project()?;
            query.only(&["asset"])?;
            let asset = query.id("asset")?;
            return Ok(Asked::Small(Box::new(move |store| {
                store
                    .project_has_asset(project, asset)
                    .map(|present| json!({ "type": "asset_presence", "present": present }))
                    .map_err(|error| (READ_FAILED, format!("the database cannot be read: {error}")))
            })));
        }
        ("catalogue_library", "context") => {
            everywhere()?;
            query.only(&["projects", "types"])?;
            let scope = query.scope()?;
            Box::new(move |store, out| store.browse_library(out, &scope))
        }
        ("catalogue_library", "extensions") => {
            everywhere()?;
            query.only(&["include_archived"])?;
            let include_archived = query.flag("include_archived")?;
            Box::new(move |store, out| store.browse_extensions(out, &Scope::default(), include_archived))
        }
        ("catalogue_library", "page") => {
            everywhere()?;
            query.only(&with(&["projects", "types", "categories", "uncategorized", "page", "page_size", "slideshow"]))?;
            let assets = LibraryAssets {
                scope: query.scope()?,
                filters: query.filters()?,
                categories: query.texts("categories")?,
                uncategorized: query.flag("uncategorized")?,
                order: query.order(true)?,
            };
            let (paging, slideshow) = (query.paging()?, query.flag("slideshow")?);
            Box::new(move |store, out| store.browse_library_assets(out, &assets, paging, slideshow))
        }
        ("catalogue_release", "assets") => {
            let release = subject_id(subject, "release")?;
            query.only(&["search", "extension", "category", "selection", "page", "page_size", "described"])?;
            let managed = ManagedAssets {
                release,
                search: query.text("search")?.filter(|search| !search.is_empty()),
                extension: query.text("extension")?.filter(|extension| !extension.is_empty()),
                category: query.integer("category", 1, MAX_INTEGER)?,
                saved_only: query.choice("selection", &[("selected", true), ("all", false)])?,
                paging: query.paging()?,
                described: query.ids("described")?.unwrap_or_default(),
            };
            Box::new(move |store, out| store.browse_managed_assets(out, &managed))
        }
        ("catalogue_picker", "projects") => {
            everywhere()?;
            query.only(&["query", "after_text", "after_id", "limit"])?;
            let picking = query.picking()?;
            Box::new(move |store, out| store.pick_projects(out, &picking))
        }
        ("catalogue_picker", "assets") => {
            let project = project()?;
            query.only(&["query", "after_text", "after_id", "limit"])?;
            let picking = query.picking()?;
            Box::new(move |store, out| store.pick_assets(out, project, &picking))
        }
        ("catalogue_tags", "list") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_tags(out, None))
        }
        ("catalogue_tags", "tag") => {
            let tag = subject_id(subject, "tag")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_tags(out, Some(tag)))
        }
        ("catalogue_tags", "project") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_project_tags(out, project))
        }
        ("catalogue_tags", "asset") => {
            let asset = subject_id(subject, "asset")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_asset_tags(out, asset))
        }
        ("catalogue_tags", "assigned") => {
            everywhere()?;
            query.only(&["projects", "assets"])?;
            let projects = query.ids("projects")?.unwrap_or_default();
            let assets = query.ids("assets")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_assigned_tags(out, &projects, &assets))
        }
        ("catalogue_options", "catalogues") => {
            everywhere()?;
            query.only(&["catalogue"])?;
            let catalogue = match query.text("catalogue")? {
                None => None,
                Some(name) => Some(Catalogue::parse(&name).ok_or_else(|| query.refuse("catalogue", "a known"))?),
            };
            Box::new(move |store, out| store.browse_options(out, catalogue))
        }
        ("catalogue_settings", "application") => {
            let project = subject.map(|_| project()).transpose()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_settings(out, project))
        }
        ("catalogue_settings", "image_rebuild") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_rebuild(out))
        }
        ("catalogue_settings", "release_notifications") => {
            everywhere()?;
            query.only(&["time_zone"])?;
            let zone = query.text("time_zone")?.filter(|zone| valid_zone(zone)).ok_or_else(|| query.refuse("time_zone", "a zone name of 1 to 128 bytes as"))?;
            Box::new(move |store, out| store.browse_notifications(out, &zone, now_ms()))
        }
        ("catalogue_settings", "logs") => {
            everywhere()?;
            query.only(&["level", "kind", "subsystem", "time", "page_size", "page"])?;
            let asked = logs::Asked {
                page_size: query.text("page_size")?,
                page: query.integer("page", 1, MAX_INTEGER)?.unwrap_or(1),
                ..filters()?
            };
            Box::new(move |store, out| store.browse_logs(out, &asked, now_ms()))
        }
        ("catalogue_settings", "log_choices") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_log_choices(out))
        }
        ("catalogue_settings", "log_export") => {
            everywhere()?;
            query.only(&["level", "kind", "subsystem", "time"])?;
            let asked = filters()?;
            Box::new(move |store, out| store.browse_log_export(out, &asked, now_ms()))
        }
        ("catalogue_processing", "presets") => {
            everywhere()?;
            query.only(&["operation_type"])?;
            let kind = match query.text("operation_type")? {
                None => None,
                Some(name) => Some(Type::parse(&name).ok_or_else(|| query.refuse("operation_type", "a known"))?),
            };
            Box::new(move |store, out| store.browse_presets(out, kind))
        }
        ("catalogue_processing", "preset") => {
            let preset = subject_id(subject, "preset")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_preset(out, preset))
        }
        ("catalogue_processing", "created_presets") => {
            everywhere()?;
            query.only(&["operations"])?;
            let operations = operations()?;
            Box::new(move |store, out| store.browse_created_presets(out, &operations))
        }
        ("catalogue_processing", "scale_maps") => {
            everywhere()?;
            query.only(&["canonical"])?;
            let canonical = query.flag("canonical")?;
            Box::new(move |store, out| store.browse_scale_maps(out, canonical))
        }
        ("catalogue_processing", "watermarks") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_watermarks(out, None))
        }
        ("catalogue_processing", "watermark") => {
            let watermark = subject_id(subject, "watermark")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_watermarks(out, Some(watermark)))
        }
        ("catalogue_processing", "default_watermark") => {
            everywhere()?;
            query.only(&[])?;
            Box::new(|store, out| store.browse_default_watermark(out))
        }
        ("catalogue_books", "books") => {
            everywhere()?;
            query.only(&["chapters"])?;
            let chapters = query.flag("chapters")?;
            Box::new(move |store, out| store.browse_books(out, chapters))
        }
        ("catalogue_books", "book") => {
            let book = subject_id(subject, "book")?;
            query.only(&["chapters"])?;
            let chapters = query.flag("chapters")?;
            Box::new(move |store, out| store.browse_book(out, book, chapters))
        }
        ("catalogue_books", "chapter") => {
            let chapter = subject_id(subject, "chapter")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_chapter(out, chapter))
        }
        ("catalogue_books", "contents") => {
            let book = subject_id(subject, "book")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_contents(out, book))
        }
        ("catalogue_books", "page_texts") => {
            let book = subject_id(subject, "book")?;
            query.only(&["pages"])?;
            let pages = query.ids("pages")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_page_texts(out, book, &pages))
        }
        ("catalogue_books", "covers") => {
            everywhere()?;
            query.only(&["books"])?;
            let books = query.ids("books")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_covers(out, &books))
        }
        ("catalogue_books", "covered") => {
            let asset = subject_id(subject, "asset")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_covered(out, asset))
        }
        ("catalogue_books", "managed") => {
            everywhere()?;
            query.only(&["id"])?;
            let id = query.text("id")?.filter(|id| !id.is_empty()).ok_or_else(|| query.refuse("id", "the id of a managed image as"))?;
            Box::new(move |store, out| store.browse_managed(out, &id))
        }
        ("catalogue_books", "link") => {
            everywhere()?;
            query.only(&["slug", "path"])?;
            let part = |name| query.text(name)?.ok_or_else(|| query.refuse(name, "a string"));
            let (slug, path) = (part("slug")?, part("path")?);
            Box::new(move |store, out| store.browse_link(out, &slug, &path))
        }
        ("catalogue_books", "previews") => {
            let book = subject_id(subject, "book")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_previews(out, book))
        }
        ("catalogue_book_export", "books") => {
            everywhere()?;
            query.only(&["books"])?;
            let books = query.ids("books")?.unwrap_or_default();
            if books.is_empty() || books.len() > transfer::BOOKS {
                return Err(query.refuse("books", "from 1 to 256 ids of Books as"));
            }
            Box::new(move |store, out| store.browse_export(out, &books))
        }
        ("catalogue_releases", "list") => {
            everywhere()?;
            query.only(&[
                "search", "projects", "types", "asset", "schedule", "today", "include_archived", "active_projects", "sort", "order", "page",
                "page_size",
            ])?;
            let asked = ReleaseList {
                search: query.text("search")?.filter(|search| !search.is_empty()),
                projects: query.ids("projects")?.unwrap_or_default(),
                types: query.texts("types")?.unwrap_or_default(),
                asset: query.integer("asset", 1, MAX_INTEGER)?,
                schedule: query.choice(
                    "schedule",
                    &[
                        ("any", Schedule::Any),
                        ("overdue", Schedule::Overdue),
                        ("today", Schedule::Today),
                        ("upcoming", Schedule::Upcoming),
                        ("unscheduled", Schedule::Unscheduled),
                    ],
                )?,
                today: query.day("today")?,
                include_archived: query.flag("include_archived")?,
                active_projects: query.flag("active_projects")?,
                sort: query.choice(
                    "sort",
                    &[
                        ("updated", ReleaseSort::Updated),
                        ("created", ReleaseSort::Created),
                        ("planned", ReleaseSort::Planned),
                        ("title", ReleaseSort::Title),
                    ],
                )?,
                descending: query.descending()?,
                page: query.integer("page", 1, MAX_INTEGER)?.unwrap_or(1),
                size: query.integer("page_size", 1, PAGE_LIMIT)?.unwrap_or(25),
            };
            Box::new(move |store, out| store.browse_releases(out, &asked))
        }
        ("catalogue_releases", "release") => {
            let release = subject_id(subject, "release")?;
            query.only(&["complete"])?;
            let complete = query.flag("complete")?;
            Box::new(move |store, out| store.browse_release(out, release, complete))
        }
        ("catalogue_releases", "project") => {
            let project = project()?;
            query.only(&["active", "recent"])?;
            let (active, recent) = (query.limit("active")?, query.limit("recent")?);
            Box::new(move |store, out| store.browse_project_releases(out, project, active, recent))
        }
        ("catalogue_releases", "recent") => {
            everywhere()?;
            query.only(&["projects"])?;
            let projects = query.ids("projects")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_recent_releases(out, &projects))
        }
        ("catalogue_releases", "targets") => {
            let project = project()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_targets(out, project))
        }
        ("catalogue_releases", "assets") => {
            everywhere()?;
            query.only(&["assets"])?;
            let assets = query.ids("assets")?.unwrap_or_default();
            Box::new(move |store, out| store.browse_asset_states(out, &assets))
        }
        ("catalogue_releases", "calendar") => {
            everywhere()?;
            query.only(&["from", "until", "projects", "types"])?;
            let from = query.day("from")?;
            // The month after the last one of a four-digit year has no day.
            let until = query.text("until")?.filter(|day| day.len() == 10).ok_or_else(|| query.refuse("until", "a day (YYYY-MM-DD) as"))?;
            let (projects, types) = (query.ids("projects")?.unwrap_or_default(), query.texts("types")?.unwrap_or_default());
            Box::new(move |store, out| store.browse_calendar(out, &from, &until, &projects, &types))
        }
        ("catalogue_releases", "dashboard") => {
            everywhere()?;
            query.only(&[
                "today", "week_end", "tomorrow", "strip_from", "strip_until", "later", "undated", "published", "open_days", "projects",
                "retained",
            ])?;
            let days = Days {
                today: query.day("today")?,
                week_end: query.day("week_end")?,
                tomorrow: query.day("tomorrow")?,
                strip: (query.day("strip_from")?, query.day("strip_until")?),
                later: query.limit("later")?,
                undated: query.limit("undated")?,
                published: query.limit("published")?,
                open_days: query.limit("open_days")?,
                projects: query.limit("projects")?,
                retained: query.ids("retained")?.unwrap_or_default(),
            };
            Box::new(move |store, out| store.browse_release_dashboard(out, &days))
        }
        ("catalogue_notes", "note") => {
            let note = note()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_page(out, note))
        }
        ("catalogue_notes", "notes") => {
            query.only(&["texts", "within"])?;
            let (texts, within) = (query.flag("texts")?, query.flag("within")?);
            let listed = match subject {
                None if !within => Listed::All,
                Some(_) if !within => Listed::Of(container()?),
                _ => Listed::Within(subject_id(subject, "book")?),
            };
            Box::new(move |store, out| store.browse_pages(out, listed, texts))
        }
        ("catalogue_notes", "hierarchy") => {
            let book = subject_id(subject, "book")?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_hierarchy(out, book))
        }
        ("catalogue_notes", "related") => {
            let project = project()?;
            query.only(&["texts"])?;
            let texts = query.flag("texts")?;
            Box::new(move |store, out| store.browse_related(out, project, texts))
        }
        ("catalogue_notes", "revisions") => {
            let note = note()?;
            query.only(&[])?;
            Box::new(move |store, out| store.browse_revisions(out, note))
        }
        ("catalogue_notes", "revision") => {
            let note = note()?;
            query.only(&["revision"])?;
            let revision = query.id("revision")?;
            Box::new(move |store, out| store.browse_revision(out, note, revision))
        }
        ("catalogue_notes", "created") => {
            everywhere()?;
            query.only(&["operations"])?;
            let operations = operations()?;
            Box::new(move |store, out| store.browse_created_pages(out, &operations))
        }
        ("catalogue_notes", "deletion") => {
            everywhere()?;
            query.only(&["deletion", "owner_key"])?;
            let named = undo::Named { deletion: identity("deletion")?, owner_key: identity("owner_key")? };
            let admitted = deleted.admits(&named.owner_key);
            Box::new(move |store, out| if admitted { store.browse_deletion(out, &named) } else { Ok(()) })
        }
        ("catalogue_notes", "deletions") => {
            let parent = container()?;
            query.only(&["owner_key"])?;
            let owner_key = identity("owner_key")?;
            let admitted = deleted.admits(&owner_key);
            Box::new(move |store, out| if admitted { store.browse_deletions(out, &owner_key, parent) } else { Ok(()) })
        }
        _ => {
            return Err(malformed(format!("\"{kind}\" has no read {:?}", crate::specification::shown(name))));
        }
    };
    Ok(Asked::Paged(paged))
}

#[cfg(test)]
mod tests;
