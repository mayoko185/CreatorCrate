//! What the database holds of the physical lifecycle of a project
//! ([`crate::projects`]): its creation, the change of its record, the
//! relocation of its directory and its deletion.
//!
//! **One transaction, one decision.** Everything a project is made of (its
//! record, tags, categories, asset browser preference and the binding of its
//! directory) appears in one transaction and disappears in one, so no reader
//! ever meets a part of it. No transaction spans storage: what storage is asked
//! for in between is recorded beforehand.
//!
//! **Reserving an id.** The directory of a project is named by its id, so the
//! id has to be known before the directory exists, and the project may only
//! appear after it does. `projects.id` is `AUTOINCREMENT`: SQLite never gives an
//! id out again, whatever became of its row. A record that is inserted and
//! deleted in one transaction therefore reserves its id for good, and no other
//! connection ever sees it. Nothing is predicted from the ids in use.
//!
//! **The record of what is under way** is an ordinary native operation
//! (`native_operations`) whose paths are relative to the projects root, under a
//! label of its own ([`ROOT_LABEL`]). It has no reference to the project, so it
//! exists before the project does and after it is gone. Work on the files
//! inside a project's directory is recorded under another label and never meets
//! it. Its one item names the directory it creates or moves and is pending for
//! as long as storage may not be what the records say. It keeps the ownership
//! token, by which alone the directory is recognized again
//! ([`Store::interrupted_projects`]).
//!
//! **What is refused.** The directory is neither moved nor deleted while
//! anything recorded still protects a path in it: an unsettled native item, the
//! evidence of an outgoing writer, or another operation of this kind.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use super::category::management::{js_trim, utf16_units, validate_directory_slug};
use super::creation::{Catalogue, Decided, FieldMessage, Refusal};
use super::logs::Record;
use super::records::{Effect, ItemOutcome, ItemState, OperationFields, OperationId, Phase, PlannedItem, Write};
use super::tagging::{PROJECT_ARCHIVED, PROJECT_NOT_FOUND};
use super::{PersistenceError, Store, now_ms, options};
use crate::durable::{Names, Relation, relation};
use crate::text::{self, weblink};

/// The label of the projects root itself, under which these operations are
/// recorded.
pub const ROOT_LABEL: &str = "project-directories";

pub const INVALID: &str = "PROJECT_INVALID";
/// Something recorded still protects files of the project.
pub const RECOVERY_PENDING: &str = "PROJECT_RECOVERY_PENDING";
/// The project's record is no longer what the operation was decided from.
pub const CHANGED: &str = "PROJECT_CHANGED";
/// Something else has the directory's new name.
pub const DESTINATION_EXISTS: &str = "DESTINATION_EXISTS";

const TITLE_UNITS: usize = 200;
const DESCRIPTION_UNITS: usize = 4000;
const NOTES_UNITS: usize = 10_000;
const TITLE_TAKEN: &str = "A project with this title already exists.";
const TAG_GONE: &str = "One or more selected tags no longer exists. Refresh and try again.";
const ARCHIVED_MESSAGE: &str = "Archived projects cannot be edited.";

/// The most bytes the names and slugs of the default categories a creation
/// copies may take, and how many they may be.
pub const CATEGORY_BYTES: usize = 128 * 1024;
pub const CATEGORIES: usize = 1024;

/// How an operation that was completed settles, and one of which nothing was
/// left.
pub const COMPLETED: &str = "completed";
pub const COMPENSATED: &str = "compensated";
/// The project is deleted; its directory could not be removed whole.
pub const CLEANUP_INCOMPLETE: &str = "cleanup_incomplete";
/// What is there could not be recognized or was not empty: it stays.
pub const KEPT: &str = "kept";

/// The operations recorded here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Creation,
    Relocation,
    Deletion,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Creation => "project_create",
            Kind::Relocation => "project_relocate",
            Kind::Deletion => "project_delete",
        }
    }

    fn parse(label: &str) -> Option<Kind> {
        [Kind::Creation, Kind::Relocation, Kind::Deletion].into_iter().find(|kind| kind.label() == label)
    }
}

/// The name of project `id`'s directory while its slug is `slug`.
pub fn directory_name(id: i64, slug: &str) -> String {
    format!("{id:06}-{slug}")
}

/// A project's fields as submitted. `None` is a field that was not, or that
/// holds no text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    pub title: String,
    pub description: String,
    pub notes: String,
    pub status: Option<String>,
    pub project_type: Option<String>,
    pub link: Option<String>,
    /// Each once. `None` leaves the tags of an existing project as they are.
    pub tags: Option<Vec<i64>>,
}

/// Those fields as they are stored.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Valid<'f> {
    title: &'f str,
    slug: String,
    description: &'f str,
    notes: &'f str,
    status: String,
    project_type: String,
    link: Option<&'f str>,
}

/// A project's record as a decision tells it: without the texts whose
/// submitted form is what is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    pub title: String,
    pub slug: String,
    pub status: String,
    pub project_type: String,
    pub link: Option<String>,
    pub directory: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const COLUMNS: &str = "id, title, slug, status, project_type, patreon_url, project_dir, created_at, updated_at";

fn project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        title: row.get(1)?,
        slug: row.get(2)?,
        status: row.get(3)?,
        project_type: row.get(4)?,
        link: row.get(5)?,
        directory: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

impl Project {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id, "title": self.title, "slug": self.slug, "status": self.status, "project_type": self.project_type,
            "patreon_url": self.link, "project_dir": self.directory, "created_at": self.created_at, "updated_at": self.updated_at,
            "archived_at": null,
        })
    }
}

/// A creation that is recorded: the project's id, and what its directory holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub project: i64,
    pub directory: String,
    /// The default categories enabled as it began, by name and slug, in their
    /// order: the project's own, whatever becomes of the defaults meanwhile.
    pub categories: Vec<(String, String)>,
}

/// How a project's directory is recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub project: i64,
    pub directory: Option<String>,
    /// Its ownership token, and whether that is established.
    pub owner: Option<(String, bool)>,
}

/// What a submitted change of a project comes to.
#[derive(Debug, PartialEq, Eq)]
pub enum Updating {
    /// It concerned the record alone and is made.
    Updated(Project),
    /// The directory's name changes with it, to `to`. Nothing is written yet.
    Relocates { from: Recorded, to: String },
}

/// What a deletion comes to.
#[derive(Debug, PartialEq, Eq)]
pub enum Deleting {
    /// The project had no directory and is deleted.
    Deleted { title: String },
    /// Its directory goes first. Nothing is written yet.
    Directory { title: String, from: Recorded },
}

/// An operation another process left, with what the records say now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interrupted {
    pub id: OperationId,
    pub kind: Kind,
    /// Of the database generation that is served.
    pub current: bool,
    pub project: i64,
    pub token: String,
    /// The directory it was moved from; none for a creation.
    pub from: Option<String>,
    /// The directory it was creating, or moved to.
    pub to: String,
    /// The name a creation prepares the directory under.
    pub staged: String,
    /// The project's record as it is now, none without one.
    pub recorded: Option<Recorded>,
    /// Whether any project has the token.
    pub held: bool,
}

/// Which text a refused option names.
fn option_message(catalogue: Catalogue, values: &[String]) -> FieldMessage {
    let (field, noun) = match catalogue {
        Catalogue::Status => ("status", "Status"),
        Catalogue::ProjectType => ("projectType", "Project type"),
    };
    FieldMessage { field, message: format!("{noun} must be one of: {}.", values.join(", ")) }
}

fn item(state: ItemState, pending: bool, detail: Option<&str>) -> ItemOutcome {
    ItemOutcome {
        state,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending,
        detail: detail.map(str::to_owned),
    }
}

fn recorded(conn: &Connection, project: i64) -> rusqlite::Result<Option<Recorded>> {
    conn.query_row(
        "SELECT p.project_dir, w.token, w.state = 'bound' FROM projects AS p
         LEFT JOIN project_directory_ownership AS w ON w.project_id = p.id WHERE p.id = ?1",
        [project],
        |row| {
            let token: Option<String> = row.get(1)?;
            let bound: Option<bool> = row.get(2)?;
            Ok(Recorded { project, directory: row.get(0)?, owner: token.zip(bound) })
        },
    )
    .optional()
}

fn token_context(token: &str) -> String {
    json!({ "project_directory": { "token": token } }).to_string()
}

fn token_of(context: Option<&str>) -> Option<String> {
    let context: Value = serde_json::from_str(context?).ok()?;
    Some(context.get("project_directory")?.get("token")?.as_str()?.to_owned())
}

/// What settling an operation tells the application's log.
pub struct Told<'a> {
    pub level: &'static str,
    pub kind: &'static str,
    pub event: &'static str,
    pub message: &'static str,
    pub project: i64,
    pub context: &'a Value,
}

impl Write<'_> {
    /// A record of the log beside what it is about, which is never undone for
    /// want of it.
    pub fn log_project(&self, told: &Told<'_>) {
        let _ = self.append_log(&Record {
            occurred_at_ms: now_ms(),
            level: told.level,
            kind: told.kind,
            subsystem: "projects".to_owned(),
            event: told.event.to_owned(),
            message: told.message.to_owned(),
            project: Some(told.project),
            correlation: None,
            context: told.context.to_string(),
        });
    }

    fn log_activity(&self, event: &'static str, project: i64, context: &Value) {
        self.log_project(&Told { level: "info", kind: "activity", event, message: "Project activity completed.", project, context });
    }

    fn option_values(&self, catalogue: Catalogue) -> Result<Vec<String>, PersistenceError> {
        let mut values = options::values(self.conn, catalogue)?;
        if catalogue == Catalogue::Status {
            values.retain(|value| value != options::ARCHIVED);
        }
        Ok(values)
    }

    /// The fields as they are stored, or why they are refused: `existing` is
    /// the project that is changed, none for a new one.
    fn valid_project<'f>(&self, fields: &'f Fields, existing: Option<&Project>) -> Result<Decided<Valid<'f>>, PersistenceError> {
        let submitted = |value: &'f Option<String>| value.as_deref().filter(|value| !value.is_empty());
        let (mut status, mut project_type) = (submitted(&fields.status).map(str::to_owned), submitted(&fields.project_type).map(str::to_owned));
        let (statuses, types) = (self.option_values(Catalogue::Status)?, self.option_values(Catalogue::ProjectType)?);
        match existing {
            Some(existing) => {
                project_type.get_or_insert_with(|| existing.project_type.clone());
            }
            None => {
                for (value, values, key, field, label) in [
                    (&mut status, &statuses, "page_defaults.new_project.status", "status", "Status"),
                    (&mut project_type, &types, "page_defaults.new_project.project_type", "projectType", "Type"),
                ] {
                    if value.is_none() {
                        *value = self.meta(key)?.filter(|saved| values.contains(saved));
                        if value.is_none() {
                            let message = format!("The configured New Project {label} default is missing or unavailable. Choose a valid default in Settings.");
                            return Ok(Err(Refusal::field(INVALID, field, message)));
                        }
                    }
                }
            }
        }
        let title = js_trim(&fields.title);
        let mut wrong = Vec::new();
        let mut say = |field: &'static str, message: String| wrong.push(FieldMessage { field, message });
        match utf16_units(title) {
            0 => say("title", "Title is required.".to_owned()),
            units if units > TITLE_UNITS => say("title", format!("Title must be {TITLE_UNITS} characters or fewer.")),
            _ => {}
        }
        if utf16_units(&fields.description) > DESCRIPTION_UNITS {
            say("description", format!("Description must be {DESCRIPTION_UNITS} characters or fewer."));
        }
        if utf16_units(&fields.notes) > NOTES_UNITS {
            say("notes", format!("Notes must be {NOTES_UNITS} characters or fewer."));
        }
        let (status, project_type) = (status.unwrap_or_default(), project_type.unwrap_or_default());
        if !statuses.contains(&status) {
            wrong.push(option_message(Catalogue::Status, &statuses));
        }
        if !types.contains(&project_type) {
            wrong.push(option_message(Catalogue::ProjectType, &types));
        }
        let link = submitted(&fields.link);
        if link.is_some_and(|link| !weblink::valid(link)) {
            wrong.push(FieldMessage { field: "patreonUrl", message: "Project link must be a valid absolute HTTP or HTTPS URL.".to_owned() });
        }
        if !wrong.is_empty() {
            return Ok(Err(Refusal { code: INVALID, fields: wrong }));
        }
        let slug = text::slug(title);
        let taken = self
            .conn
            .prepare("SELECT 1 FROM projects WHERE slug = ?1 AND id IS NOT ?2")?
            .exists(params![slug, existing.map(|existing| existing.id)])?;
        if taken {
            return Ok(Err(Refusal::field(INVALID, "title", TITLE_TAKEN)));
        }
        if let Some(tags) = &fields.tags
            && !self.tags_exist(tags)?
        {
            return Ok(Err(Refusal::field(INVALID, "tagIds", TAG_GONE)));
        }
        Ok(Ok(Valid { title, slug, description: &fields.description, notes: &fields.notes, status, project_type, link }))
    }

    /// The enabled default categories, which a directory can be made for each.
    fn copied_categories(&self) -> Result<Vec<(String, String)>, PersistenceError> {
        let unusable = |why: &str| PersistenceError::Conflict(format!("the default categories cannot be copied: {why}"));
        let (count, bytes): (i64, i64) = self.conn.query_row(
            "SELECT count(*), coalesce(sum(octet_length(display_name) + octet_length(directory_slug)), 0) FROM asset_category_defaults WHERE enabled = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count > CATEGORIES as i64 || bytes > CATEGORY_BYTES as i64 {
            return Err(unusable("there are more than one project's directory is made with"));
        }
        let mut copied: Vec<(String, String)> = Vec::with_capacity(count.unsigned_abs() as usize);
        let mut statement =
            self.conn.prepare("SELECT display_name, directory_slug FROM asset_category_defaults WHERE enabled = 1 ORDER BY display_order ASC, id ASC")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (name, slug): (String, String) = (row.get(0)?, row.get(1)?);
            if validate_directory_slug(&slug).is_some() || slug.len() > 255 {
                return Err(unusable("one has a slug no directory can have"));
            }
            if copied.iter().any(|(_, other)| *other == slug) {
                return Err(unusable("two have one slug"));
            }
            copied.push((name, slug));
        }
        Ok(copied)
    }

    fn record_project_operation(
        &self,
        id: &OperationId,
        kind: Kind,
        project: i64,
        (from, to): (Option<&str>, &str),
        private: &str,
        token: &str,
    ) -> Result<(), PersistenceError> {
        self.insert_native_operation(&OperationFields {
            id,
            label: kind.label(),
            project_id: Some(project),
            root_label: ROOT_LABEL,
            private_dir: private,
            registration_context: Some(&token_context(token)),
        })?;
        let effect = if kind == Kind::Creation { Effect::CreateDirectory } else { Effect::Move };
        self.insert_plan(id, [PlannedItem { effect, path: to, source_path: from, registration_context: None }])?;
        self.advance(id, Phase::Preparing, Phase::Executing)?;
        self.admit_item(id, 0)
    }

    /// The phase of operation `id` where it is recorded, as an attempt whose
    /// commit was not confirmed finds its own.
    fn project_phase(&self, id: &OperationId) -> Result<Option<Phase>, PersistenceError> {
        Ok(self.phase_record(id)?.map(|record| record.phase))
    }

    /// Decides whether a project can be created from `fields`, reserves its id
    /// and records that its directory is being made, prepared as `staged`.
    pub fn begin_project(&self, id: &OperationId, staged: &str, token: &str, fields: &Fields) -> Result<Decided<Reserved>, PersistenceError> {
        let valid = match self.valid_project(fields, None)? {
            Ok(valid) => valid,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let categories = self.copied_categories()?;
        let known: Option<i64> =
            self.conn.query_row("SELECT project_id FROM native_operations WHERE operation_id = ?1", [id.as_str()], |row| row.get(0)).optional()?;
        let project = match known {
            Some(project) => project,
            None => {
                let project: i64 = self.conn.query_row(
                    "INSERT INTO projects (title, slug, status, project_type) VALUES (?1, ?2, ?3, ?4) RETURNING id",
                    params![valid.title, valid.slug, valid.status, valid.project_type],
                    |row| row.get(0),
                )?;
                self.conn.execute("DELETE FROM projects WHERE id = ?1", [project])?;
                let directory = directory_name(project, &valid.slug);
                self.record_project_operation(id, Kind::Creation, project, (None, &directory), staged, token)?;
                project
            }
        };
        Ok(Ok(Reserved { project, directory: directory_name(project, &valid.slug), categories }))
    }

    /// Has the project appear whole, its directory being there: everything it
    /// was decided from is decided again.
    pub fn finish_project(&self, id: &OperationId, reserved: &Reserved, token: &str, fields: &Fields) -> Result<Decided<Project>, PersistenceError> {
        let project = reserved.project;
        if self.project_phase(id)? == Some(Phase::Settled) {
            return self.project_told(project);
        }
        let valid = match self.valid_project(fields, None)? {
            Ok(valid) => valid,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if directory_name(project, &valid.slug) != reserved.directory {
            return Err(PersistenceError::Conflict("the project's directory was made for another title".to_owned()));
        }
        let created = self.conn.query_row(
            &format!(
                "INSERT INTO projects (id, title, slug, description, notes, status, project_type, patreon_url, project_dir)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING {COLUMNS}"
            ),
            params![project, valid.title, valid.slug, valid.description, valid.notes, valid.status, valid.project_type, valid.link, reserved.directory],
            project_row,
        )?;
        self.write_tags(project, fields.tags.as_deref().unwrap_or_default())?;
        let mut copy = self.conn.prepare(
            "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled) VALUES (?1, ?2, ?3, ?4, 1)",
        )?;
        for (order, (name, slug)) in (0i64..).zip(&reserved.categories) {
            copy.execute(params![project, name, slug, order])?;
        }
        self.conn.execute(
            "INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id) VALUES (?1, 'inherit', NULL)",
            [project],
        )?;
        self.conn.execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'bound')", params![project, token])?;
        self.settle_project(id, ItemState::Applied, COMPLETED, None)?;
        self.log_activity("project.created", project, &json!({ "status": created.status, "projectType": created.project_type }));
        Ok(Ok(created))
    }

    fn write_tags(&self, project: i64, wanted: &[i64]) -> Result<(), PersistenceError> {
        let current = {
            let mut statement = self.conn.prepare("SELECT tag_id FROM project_tags WHERE project_id = ?1 ORDER BY tag_id")?;
            statement.query_map([project], |row| row.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        self.replace_tags("project_tags", "project_id", project, &current, wanted).map(drop)
    }

    fn project_told(&self, project: i64) -> Result<Decided<Project>, PersistenceError> {
        let found = self.conn.query_row(&format!("SELECT {COLUMNS} FROM projects WHERE id = ?1"), [project], project_row).optional()?;
        Ok(found.ok_or(Refusal::code(PROJECT_NOT_FOUND)))
    }

    /// The project as it may be changed, or why it may not.
    fn changeable_project(&self, project: i64) -> Result<Decided<Project>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Err(match refusal.code {
                PROJECT_ARCHIVED => Refusal::field(INVALID, "general", ARCHIVED_MESSAGE),
                _ => refusal,
            }));
        }
        self.project_told(project)
    }

    fn write_project(&self, before: &Project, valid: &Valid<'_>, fields: &Fields, directory: Option<&str>) -> Result<Project, PersistenceError> {
        let id = before.id;
        let texts: (String, String) =
            self.conn.query_row("SELECT description, notes FROM projects WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let project = self.conn.query_row(
            &format!(
                "UPDATE projects SET title = ?2, slug = ?3, description = ?4, notes = ?5, status = ?6, project_type = ?7, patreon_url = ?8,
                     project_dir = coalesce(?9, project_dir), updated_at = datetime('now')
                 WHERE id = ?1 RETURNING {COLUMNS}"
            ),
            params![id, valid.title, valid.slug, valid.description, valid.notes, valid.status, valid.project_type, valid.link, directory],
            project_row,
        )?;
        if let Some(tags) = &fields.tags {
            self.write_tags(id, tags)?;
        }
        let same = |before: &Project| {
            before.title == project.title
                && before.slug == project.slug
                && before.link == project.link
                && before.status == project.status
                && before.project_type == project.project_type
        };
        if !same(before) || texts.0 != valid.description || texts.1 != valid.notes {
            self.log_activity(
                "project.updated",
                id,
                &json!({
                    "previousStatus": before.status, "status": project.status,
                    "previousProjectType": before.project_type, "projectType": project.project_type,
                }),
            );
        }
        Ok(project)
    }

    /// Changes the project's record, unless its directory has to be renamed
    /// with it.
    pub fn update_project(&self, project: i64, fields: &Fields) -> Result<Decided<Updating>, PersistenceError> {
        let before = match self.changeable_project(project)? {
            Ok(before) => before,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let valid = match self.valid_project(fields, Some(&before))? {
            Ok(valid) => valid,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if valid.slug == before.slug {
            return Ok(Ok(Updating::Updated(self.write_project(&before, &valid, fields, None)?)));
        }
        let from = recorded(self.conn, project)?.ok_or_else(|| PersistenceError::Conflict("the project is gone".to_owned()))?;
        Ok(Ok(Updating::Relocates { from, to: directory_name(project, &valid.slug) }))
    }

    /// Whether anything recorded still acts on the directory of `project`.
    /// Every path of the project's own work lies in its directory, so any that
    /// is protected is in the way, however names are compared.
    fn directory_protected(&self, project: i64, root_label: &str) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM native_operation_items AS item
                            JOIN native_operations AS operation ON operation.operation_id = item.operation_id
                            WHERE item.pending = 1 AND operation.phase <> 'settled'
                              AND operation.project_id = ?1 AND operation.root_label = ?2)
                 OR EXISTS (SELECT 1 FROM native_operations
                            WHERE phase <> 'settled' AND project_id = ?1 AND root_label = ?3)
                 OR EXISTS (SELECT 1 FROM processing_recovery_evidence WHERE project_id = ?1 AND lifecycle <> 'dispensable')",
            params![project, root_label, ROOT_LABEL],
            |row| row.get(0),
        )?)
    }

    /// Whether another project records `name` as its directory, or another
    /// operation of this kind has it, as storage that folds case takes names
    /// for one.
    fn directory_named(&self, project: i64, name: &str) -> Result<bool, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT project_dir FROM projects WHERE id <> ?1 AND project_dir IS NOT NULL
             UNION ALL SELECT item.path FROM native_operations AS operation
                 JOIN native_operation_items AS item ON item.operation_id = operation.operation_id
                 WHERE operation.phase <> 'settled' AND operation.root_label = ?2 AND item.pending = 1
             UNION ALL SELECT item.source_path FROM native_operations AS operation
                 JOIN native_operation_items AS item ON item.operation_id = operation.operation_id
                 WHERE operation.phase <> 'settled' AND operation.root_label = ?2 AND item.pending = 1 AND item.source_path IS NOT NULL",
        )?;
        let mut rows = statement.query(params![project, ROOT_LABEL])?;
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            if relation(row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?, name, Names::Folded) == Relation::Same {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Records that the directory `from` names moves to `to`, both free of
    /// anything else that is recorded.
    fn begin_move(
        &self,
        id: &OperationId,
        kind: Kind,
        from: &Recorded,
        to: &str,
        root_label: &str,
    ) -> Result<Decided<()>, PersistenceError> {
        if self.project_phase(id)? == Some(Phase::Executing) {
            return Ok(Ok(()));
        }
        if recorded(self.conn, from.project)?.as_ref() != Some(from) {
            return Ok(Err(Refusal::code(CHANGED)));
        }
        let (Some(directory), Some((token, true))) = (&from.directory, &from.owner) else {
            return Err(PersistenceError::Conflict("the project's directory is not established as its own".to_owned()));
        };
        if self.directory_protected(from.project, root_label)? {
            return Ok(Err(Refusal::code(RECOVERY_PENDING)));
        }
        if self.directory_named(from.project, to)? || self.directory_named(from.project, directory)? {
            return Ok(Err(Refusal::code(DESTINATION_EXISTS)));
        }
        self.record_project_operation(id, kind, from.project, (Some(directory), to), to, token)?;
        Ok(Ok(()))
    }

    pub fn begin_relocation(&self, id: &OperationId, from: &Recorded, to: &str, root_label: &str) -> Result<Decided<()>, PersistenceError> {
        self.begin_move(id, Kind::Relocation, from, to, root_label)
    }

    pub fn begin_deletion(&self, id: &OperationId, from: &Recorded, aside: &str, root_label: &str) -> Result<Decided<()>, PersistenceError> {
        self.begin_move(id, Kind::Deletion, from, aside, root_label)
    }

    /// Changes the project's record together with its directory's name, the
    /// directory having it already.
    pub fn finish_relocation(&self, id: &OperationId, from: &Recorded, to: &str, fields: &Fields) -> Result<Decided<Project>, PersistenceError> {
        if self.project_phase(id)? == Some(Phase::Settled) {
            return self.project_told(from.project);
        }
        if recorded(self.conn, from.project)?.as_ref() != Some(from) {
            return Ok(Err(Refusal::code(if recorded(self.conn, from.project)?.is_none() { PROJECT_NOT_FOUND } else { CHANGED })));
        }
        let before = match self.changeable_project(from.project)? {
            Ok(before) => before,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let valid = match self.valid_project(fields, Some(&before))? {
            Ok(valid) => valid,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if directory_name(from.project, &valid.slug) != to {
            return Ok(Err(Refusal::code(CHANGED)));
        }
        let project = self.write_project(&before, &valid, fields, Some(to))?;
        self.settle_project(id, ItemState::Applied, COMPLETED, None)?;
        Ok(Ok(project))
    }

    fn delete_record(&self, project: i64) -> Result<(), PersistenceError> {
        // A release keeps its project from being deleted, so these go first.
        self.conn.execute("DELETE FROM releases WHERE project_id = ?1", [project])?;
        if self.conn.execute("DELETE FROM projects WHERE id = ?1", [project])? != 1 {
            return Err(PersistenceError::Conflict("the project is gone".to_owned()));
        }
        Ok(())
    }

    /// Tells of a deletion once nothing is left of the project.
    pub fn log_deleted(&self, project: i64) {
        self.log_activity("project.deleted", project, &json!({}));
    }

    /// Deletes a project without a directory; of any other nothing yet.
    pub fn delete_project(&self, project: i64, root_label: &str) -> Result<Decided<Deleting>, PersistenceError> {
        let found = self.conn.query_row("SELECT title FROM projects WHERE id = ?1", [project], |row| row.get(0)).optional()?;
        let (Some(title), Some(from)) = (found, recorded(self.conn, project)?) else { return Ok(Err(Refusal::code(PROJECT_NOT_FOUND))) };
        if from.directory.is_some() || from.owner.is_some() {
            return Ok(Ok(Deleting::Directory { title, from }));
        }
        if self.directory_protected(project, root_label)? {
            return Ok(Err(Refusal::code(RECOVERY_PENDING)));
        }
        self.delete_record(project)?;
        self.log_deleted(project);
        Ok(Ok(Deleting::Deleted { title }))
    }

    /// Deletes the project, whose directory was moved aside. What is left is
    /// the removal of that directory.
    pub fn finish_deletion(&self, id: &OperationId, from: &Recorded) -> Result<Decided<()>, PersistenceError> {
        if self.project_phase(id)? == Some(Phase::Cleanup) {
            return Ok(Ok(()));
        }
        match recorded(self.conn, from.project)? {
            None => return Ok(Err(Refusal::code(PROJECT_NOT_FOUND))),
            Some(now) if now != *from => return Ok(Err(Refusal::code(CHANGED))),
            Some(_) => {}
        }
        self.delete_record(from.project)?;
        self.advance(id, Phase::Executing, Phase::Cleanup)?;
        Ok(Ok(()))
    }

    /// Settles operation `id` as `outcome`. Nothing of it is protected any
    /// more, and nobody is asked to look at it.
    pub fn settle_project(&self, id: &OperationId, state: ItemState, outcome: &str, detail: Option<&str>) -> Result<(), PersistenceError> {
        let Some(phase) = self.project_phase(id)? else { return Ok(()) };
        if phase == Phase::Settled {
            return Ok(());
        }
        self.record_item(id, 0, &item(state, false, detail))?;
        self.settle(id, phase, outcome)?;
        self.acknowledge(id)
    }

    /// Leaves operation `id` to be taken up again: its directory is not where
    /// the records say, and could not be put there.
    pub fn suspend_project(&self, id: &OperationId, detail: &str) -> Result<(), PersistenceError> {
        match self.project_phase(id)? {
            Some(phase @ (Phase::Executing | Phase::Attention)) => {
                self.record_item(id, 0, &item(ItemState::Uncertain, true, Some(detail)))?;
                if phase == Phase::Executing { self.advance(id, phase, Phase::Attention) } else { Ok(()) }
            }
            _ => Ok(()),
        }
    }
}

/// How a deletion stands in the records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    pub present: bool,
    /// Whether the operation is recorded, and past the project's deletion.
    pub deleted: Option<bool>,
}

impl Store {
    /// The operation that moves the directory of `project` and is not finished.
    pub(crate) fn moving_project(&self, project: i64) -> Result<Option<String>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT operation_id FROM native_operations WHERE phase <> 'settled' AND project_id = ?1 AND root_label = ?2 LIMIT 1",
                params![project, ROOT_LABEL],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The operations of this kind that no transaction settled, after row
    /// `after`, with what the records say of their projects now; with
    /// `suspended` those too that were left to be taken up again
    /// ([`Write::suspend_project`]). A record that cannot be read tells
    /// nothing.
    pub fn interrupted_projects(&self, after: i64, limit: u32, suspended: bool) -> Result<Vec<(i64, Option<Interrupted>)>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT o.rowid, o.operation_id, o.label, o.generation = ?1, o.project_id, o.registration_context, o.private_dir, i.source_path, i.path
             FROM native_operations AS o LEFT JOIN native_operation_items AS i ON i.operation_id = o.operation_id AND i.ordinal = 0
             WHERE o.phase <> 'settled' AND (?5 OR o.phase <> 'attention') AND o.root_label = ?2 AND o.rowid > ?3 ORDER BY o.rowid LIMIT ?4",
        )?;
        let mut rows = statement.query(params![self.generation(), ROOT_LABEL, after, limit, suspended])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let context: Option<String> = row.get(5)?;
            let (id, label, project): (String, String, Option<i64>) = (row.get(1)?, row.get(2)?, row.get(4)?);
            let (from, to): (Option<String>, Option<String>) = (row.get(7)?, row.get(8)?);
            let read = (|| Some((OperationId::parse(&id)?, Kind::parse(&label)?, project?, token_of(context.as_deref())?, to?)))();
            let interrupted = match read {
                None => None,
                Some((id, kind, project, token, to)) => Some(Interrupted {
                    id,
                    kind,
                    current: row.get(3)?,
                    project,
                    from,
                    to,
                    staged: row.get(6)?,
                    recorded: recorded(&self.conn, project)?,
                    held: self.ownership_holder(&token)?.is_some(),
                    token,
                }),
            };
            found.push((row.get(0)?, interrupted));
        }
        Ok(found)
    }

    /// How the deletion `id` of `project` stands.
    pub fn deletion_standing(&self, project: i64, id: &OperationId) -> Result<Standing, PersistenceError> {
        Ok(Standing {
            present: self.conn.prepare("SELECT 1 FROM projects WHERE id = ?1")?.exists([project])?,
            deleted: self
                .conn
                .query_row(
                    "SELECT phase = 'cleanup' OR coalesce(outcome IN (?2, ?3), 0) FROM native_operations WHERE operation_id = ?1",
                    [id.as_str(), COMPLETED, CLEANUP_INCOMPLETE],
                    |row| row.get(0),
                )
                .optional()?,
        })
    }
}

#[cfg(test)]
mod tests;
