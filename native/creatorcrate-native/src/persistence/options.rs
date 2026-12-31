//! The Project Status and Project Type option catalogues: two JSON documents
//! of `app_meta` (`{"version":1,"entries":[{"value","label","color"}]}`), the
//! projects that use their values and the saved defaults that name them.
//!
//! **Decisions.** Adding, recolouring, ordering, deleting and replacing an
//! option are each decided and written in the caller's one transaction, from
//! the document, the projects and the defaults that transaction reads. Their
//! order of checks and their messages are the application's own, so a client
//! presents a refusal as it always has.
//!
//! **Document.** A stored document is used only once it is a valid catalogue
//! (`super::initialize::catalogue`, the validator migration 034 also uses);
//! nothing is written over any other. It refuses a change
//! ([`DOCUMENT_MISSING`], [`DOCUMENT_INVALID`]); a keyed creation, whose
//! refusal would be final, fails instead and may be delivered again. A document may hold at most [`DOCUMENT_BYTES`]: a job
//! reserves what reading and writing one of that size holds
//! ([`WORKING_BYTES`]) before it reads any.
//!
//! **Values** are derived from the name ([`crate::text::slug`]) and never
//! change. Replacing an option deleted while in use moves its projects to the
//! replacement in the same transaction.

use std::fmt::Write as _;

use rusqlite::{Connection, OptionalExtension, params};

use super::creation::{Catalogue, Claims, Decided, OptionEntry, Refusal};
use super::initialize::catalogue::serialized_valid;
use super::records::Write;
use super::{PersistenceError, Store};
use crate::persistence::category::management::{js_trim, utf16_units};
use crate::reads::snapshot::{Halt, Snapshot};
use crate::specification::json::Node;

/// The largest catalogue document read or written.
pub const DOCUMENT_BYTES: usize = 128 * 1024;
/// What an option decision holds at most beside its request: the document as
/// read, its validation, its entries and the document written. The shortest
/// entry is 44 bytes and takes under 1 400 in all of them together.
pub const WORKING_BYTES: u64 = 32 * DOCUMENT_BYTES as u64;
/// The most UTF-16 code units of a name.
const NAME_UNITS: usize = 100;
/// The status that only archiving gives a project.
pub(super) const ARCHIVED: &str = "archived";

pub const DOCUMENT_MISSING: &str = "CATALOGUE_MISSING";
pub const DOCUMENT_INVALID: &str = "CATALOGUE_INVALID";
pub const NOT_FOUND: &str = "option_not_found";
pub const INVALID: &str = "OPTION_INVALID";
pub const NAME_TAKEN: &str = "OPTION_NAME_TAKEN";
pub const DEFAULT_REFERENCED: &str = "OPTION_DEFAULT_REFERENCED";
pub const REPLACEMENT_UNEXPECTED: &str = "OPTION_REPLACEMENT_UNEXPECTED";
pub const REPLACEMENT_REQUIRED: &str = "OPTION_REPLACEMENT_REQUIRED";
pub const REPLACEMENT_INVALID: &str = "OPTION_REPLACEMENT_INVALID";

/// The records of the options read, after the browsing reads' own.
pub mod tag {
    /// A catalogue: 0 for statuses, 1 for types. Its options follow.
    pub const CATALOGUE: u8 = 40;
    /// An option, in the catalogue's order: value, label, colour, projects
    /// using it, then the saved defaults naming it: of new projects, of the
    /// projects page, and how many projects' own.
    pub const OPTION: u8 = 41;
}

impl Catalogue {
    /// The document's key in `app_meta`.
    fn key(self) -> &'static str {
        match self {
            Catalogue::Status => "project_options.status_catalogue",
            Catalogue::ProjectType => "project_options.project_type_catalogue",
        }
    }

    /// The `projects` column holding its values.
    fn column(self) -> &'static str {
        match self {
            Catalogue::Status => "status",
            Catalogue::ProjectType => "project_type",
        }
    }

    /// The saved default of new projects, which is one value, and that of the
    /// projects page, which may be a list; the latter also exists per project.
    fn defaults(self) -> [&'static str; 2] {
        match self {
            Catalogue::Status => ["page_defaults.new_project.status", "page_defaults.projects.status"],
            Catalogue::ProjectType => ["page_defaults.new_project.project_type", "page_defaults.projects.project_type"],
        }
    }

    fn reserved(self, value: &str) -> bool {
        value == "all" || (self == Catalogue::Status && value == ARCHIVED)
    }

    /// Whether a project can never be given `value` as a replacement.
    fn refuses_replacement(self, value: &str) -> bool {
        self == Catalogue::Status && value == ARCHIVED
    }
}

/// Whether the text `value` of `table` holds `?2`: exactly, or as a string of
/// the list it is.
fn holds(table: &str) -> String {
    format!(
        "({table}.value = ?2 OR CASE WHEN json_valid({table}.value) THEN CASE WHEN json_type({table}.value) = 'array' THEN EXISTS (
         SELECT 1 FROM json_each({table}.value) AS chosen WHERE chosen.type = 'text' AND chosen.value = ?2) ELSE 0 END ELSE 0 END)"
    )
}

/// What refers to one option.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct References {
    projects: i64,
    new_projects: bool,
    projects_page: bool,
    project_defaults: i64,
}

fn references(conn: &Connection, catalogue: Catalogue, value: &str) -> rusqlite::Result<References> {
    let [new_projects, projects_page] = catalogue.defaults();
    let exists = |sql: &str, key: &str| -> rusqlite::Result<bool> {
        Ok(conn.prepare(sql)?.query_row(params![key, value], |_| Ok(())).optional()?.is_some())
    };
    Ok(References {
        projects: projects_with(conn, catalogue, value)?,
        new_projects: exists("SELECT 1 FROM app_meta WHERE key = ?1 AND value = ?2", new_projects)?,
        projects_page: exists(&format!("SELECT 1 FROM app_meta WHERE key = ?1 AND {}", holds("app_meta")), projects_page)?,
        project_defaults: conn
            .prepare(&format!(
                "SELECT COUNT(*) FROM project_page_defaults WHERE page_key = 'projects' AND option_key = ?1 AND {}",
                holds("project_page_defaults")
            ))?
            .query_row(params![catalogue.name(), value], |row| row.get(0))?,
    })
}

fn projects_with(conn: &Connection, catalogue: Catalogue, value: &str) -> rusqlite::Result<i64> {
    conn.prepare(&format!("SELECT COUNT(*) FROM projects WHERE {} = ?1", catalogue.column()))?
        .query_row([value], |row| row.get(0))
}

fn unusable(catalogue: Catalogue, why: &str) -> PersistenceError {
    PersistenceError::Conflict(format!("the Project option catalogue \"{}\" {why}", catalogue.key()))
}

/// The entries of `catalogue`, in its order; a document that cannot be used
/// is a [`PersistenceError::Conflict`].
fn entries(conn: &Connection, catalogue: Catalogue) -> Result<Vec<OptionEntry>, PersistenceError> {
    stored(conn, catalogue)?.map_err(|refusal| unusable(catalogue, &format!("cannot be used ({})", refusal.code)))
}

/// The entries of `catalogue`, in its order, or why its document cannot be
/// used.
fn stored(conn: &Connection, catalogue: Catalogue) -> Result<Decided<Vec<OptionEntry>>, PersistenceError> {
    let invalid = || Ok(Err(Refusal::code(DOCUMENT_INVALID)));
    let mut statement = conn.prepare("SELECT value FROM app_meta WHERE key = ?1")?;
    let mut rows = statement.query([catalogue.key()])?;
    let Some(row) = rows.next()? else { return Ok(Err(Refusal::code(DOCUMENT_MISSING))) };
    let Ok(document) = row.get_ref(0)?.as_str() else { return invalid() };
    if document.len() > DOCUMENT_BYTES || !serialized_valid(document) {
        return invalid();
    }
    let [Some(list)] = Node::root(document.as_bytes()).fields(["entries"]) else { return invalid() };
    let mut entries = Vec::with_capacity(list.elements().count());
    for entry in list.elements() {
        let [value, label, color] = entry.fields(["value", "label", "color"]).map(|text| text.and_then(|text| text.string()));
        match (value, label, color) {
            (Some(value), Some(label), Some(color)) => entries.push(OptionEntry { value, label, color }),
            _ => return invalid(),
        }
    }
    Ok(Ok(entries))
}

/// The values of `catalogue`, in its order.
pub(super) fn values(conn: &Connection, catalogue: Catalogue) -> Result<Vec<String>, PersistenceError> {
    Ok(entries(conn, catalogue)?.into_iter().map(|entry| entry.value).collect())
}

/// The option `value` of `catalogue`, if it is listed. A document that cannot
/// be read is a [`PersistenceError::Conflict`].
pub(super) fn entry(conn: &Connection, catalogue: Catalogue, value: &str) -> Result<Option<OptionEntry>, PersistenceError> {
    Ok(entries(conn, catalogue)?.into_iter().find(|entry| entry.value == value))
}

/// The document of `entries`, as the application serializes it.
fn document(entries: &[OptionEntry]) -> String {
    let mut out = String::from(r#"{"version":1,"entries":["#);
    let text = |out: &mut String, name: &str, value: &str| {
        let _ = write!(out, r#""{name}":{}"#, serde_json::Value::from(value));
    };
    for (index, entry) in entries.iter().enumerate() {
        out.push_str(if index == 0 { "{" } else { ",{" });
        text(&mut out, "value", &entry.value);
        out.push(',');
        text(&mut out, "label", &entry.label);
        out.push(',');
        text(&mut out, "color", &entry.color);
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// `value` as `/^[a-z0-9]+(?:-[a-z0-9]+)*$/` accepts it.
fn value_form(value: &str) -> bool {
    value
        .split('-')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// A submitted colour, normalized: `#` and six upper-case hexadecimal digits.
fn color(submitted: &str) -> Option<String> {
    let color = js_trim(submitted).to_uppercase();
    let digits = color.strip_prefix('#')?;
    (digits.len() == 6 && digits.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))).then_some(color)
}

const COLOR_MESSAGE: &str = "Color must be a six-digit hexadecimal value such as #22D3EE.";

fn missing(value: &str) -> Refusal {
    Refusal::field(NOT_FOUND, "value", format!("Project option \"{value}\" does not exist."))
}

impl Write<'_> {
    fn write_options(&self, catalogue: Catalogue, entries: &[OptionEntry]) -> Result<(), PersistenceError> {
        let document = document(entries);
        if document.len() > DOCUMENT_BYTES {
            return Err(unusable(catalogue, "would be larger than a catalogue can be"));
        }
        if !serialized_valid(&document) {
            return Err(unusable(catalogue, "would be invalid"));
        }
        self.conn.execute(
            "INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![catalogue.key(), document],
        )?;
        Ok(())
    }

    /// Appends an option of the submitted name and colour.
    pub fn add_option(&self, catalogue: Catalogue, name: &str, submitted: &str) -> Result<Decided<OptionEntry>, PersistenceError> {
        let label = js_trim(name);
        let value = crate::text::slug(label);
        let problem = if !value_form(&value) {
            Some("Name must produce a valid option value.".to_owned())
        } else if catalogue.reserved(&value) {
            Some(format!("The value \"{value}\" is reserved."))
        } else if utf16_units(label) > NAME_UNITS {
            Some(format!("Name must be {NAME_UNITS} characters or fewer."))
        } else {
            None
        };
        let color = color(submitted);
        if problem.is_some() || color.is_none() {
            let mut refusal = Refusal::code(INVALID);
            refusal.fields.extend(problem.map(|message| super::creation::FieldMessage { field: "name", message }));
            if color.is_none() {
                refusal.fields.push(super::creation::FieldMessage { field: "color", message: COLOR_MESSAGE.to_owned() });
            }
            return Ok(Err(refusal));
        }
        let mut entries = entries(self.conn, catalogue)?;
        if entries.iter().any(|entry| entry.value == value) {
            let message = format!("An option with value \"{value}\" already exists.");
            return Ok(Err(Refusal::field(NAME_TAKEN, "name", message)));
        }
        if entries.iter().any(|entry| crate::text::same_name(&entry.label, label)) {
            let message = format!("An option named \"{label}\" already exists.");
            return Ok(Err(Refusal::field(NAME_TAKEN, "name", message)));
        }
        let entry = OptionEntry { value, label: label.to_owned(), color: color.unwrap_or_default() };
        entries.push(entry.clone());
        self.write_options(catalogue, &entries)?;
        Ok(Ok(entry))
    }

    /// Records the option `value` as what the operation of `claims` created;
    /// the row's id is the receipt's reference.
    pub fn record_created_option(&self, catalogue: Catalogue, value: &str, claims: &Claims) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row(
            "INSERT INTO project_option_creation_operations (catalogue, option_value, operation_id) VALUES (?1, ?2, ?3) RETURNING id",
            params![catalogue.name(), value, claims.operation_id()],
            |row| row.get(0),
        )?)
    }

    /// Gives the option `value` the submitted colour.
    pub fn recolor_option(&self, catalogue: Catalogue, value: &str, submitted: &str) -> Result<Decided<OptionEntry>, PersistenceError> {
        let Some(color) = color(submitted) else {
            return Ok(Err(Refusal::field(INVALID, "color", COLOR_MESSAGE)));
        };
        let mut entries = match stored(self.conn, catalogue)? {
            Ok(entries) => entries,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Some(at) = entries.iter().position(|entry| entry.value == value) else { return Ok(Err(missing(value))) };
        entries[at].color = color;
        self.write_options(catalogue, &entries)?;
        Ok(Ok(entries.swap_remove(at)))
    }

    /// Orders the catalogue as `ordered` lists its values, which must be all
    /// of them, once each. Returns how many there are.
    pub fn reorder_options(&self, catalogue: Catalogue, ordered: &[String]) -> Result<Decided<usize>, PersistenceError> {
        let mut distinct: Vec<&str> = ordered.iter().map(String::as_str).collect();
        distinct.sort_unstable();
        if distinct.windows(2).any(|pair| pair[0] == pair[1]) {
            return Ok(Err(Refusal::field(INVALID, "orderedValues", "Order must not contain duplicate values.")));
        }
        let mut entries = match stored(self.conn, catalogue)? {
            Ok(entries) => entries,
            Err(refusal) => return Ok(Err(refusal)),
        };
        entries.sort_unstable_by(|a, b| a.value.cmp(&b.value));
        if entries.len() != distinct.len() || entries.iter().zip(&distinct).any(|(entry, value)| entry.value != *value) {
            let message = "Order must contain every current catalogue value exactly once.";
            return Ok(Err(Refusal::field(INVALID, "orderedValues", message)));
        }
        let mut positions: Vec<usize> = (0..ordered.len()).collect();
        positions.sort_unstable_by(|a, b| ordered[*a].cmp(&ordered[*b]));
        let mut placed: Vec<(usize, OptionEntry)> = positions.into_iter().zip(entries).collect();
        placed.sort_unstable_by_key(|(position, _)| *position);
        let entries: Vec<OptionEntry> = placed.into_iter().map(|(_, entry)| entry).collect();
        self.write_options(catalogue, &entries)?;
        Ok(Ok(entries.len()))
    }

    /// Deletes the option `value`, moving the projects that use it to
    /// `replacement`: one is required exactly when any does. A saved default
    /// that names the option refuses its deletion. Returns how many projects
    /// were moved.
    pub fn delete_option(&self, catalogue: Catalogue, value: &str, replacement: Option<&str>) -> Result<Decided<i64>, PersistenceError> {
        if !value_form(value) {
            return Ok(Err(Refusal::field(INVALID, "value", "A valid Project option value is required.")));
        }
        let mut entries = match stored(self.conn, catalogue)? {
            Ok(entries) => entries,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Some(at) = entries.iter().position(|entry| entry.value == value) else { return Ok(Err(missing(value))) };
        let found = references(self.conn, catalogue, value)?;
        if found.new_projects || found.projects_page || found.project_defaults > 0 {
            return Ok(Err(Refusal::code(DEFAULT_REFERENCED)));
        }
        let replacement = match (found.projects, replacement) {
            (0, None) => None,
            (0, Some(_)) => return Ok(Err(Refusal::code(REPLACEMENT_UNEXPECTED))),
            (_, None) => return Ok(Err(Refusal::code(REPLACEMENT_REQUIRED))),
            (_, Some(replacement)) => {
                let listed = entries.iter().any(|entry| entry.value == replacement);
                if !listed || replacement == value || catalogue.refuses_replacement(replacement) {
                    return Ok(Err(Refusal::code(REPLACEMENT_INVALID)));
                }
                Some(replacement)
            }
        };
        if let Some(replacement) = replacement {
            let column = catalogue.column();
            let moved = self.conn.execute(
                &format!("UPDATE projects SET {column} = ?1, updated_at = datetime('now') WHERE {column} = ?2"),
                params![replacement, value],
            )?;
            if i64::try_from(moved) != Ok(found.projects) || projects_with(self.conn, catalogue, value)? != 0 {
                return Err(PersistenceError::Conflict(format!("the projects of option \"{value}\" were not all moved")));
            }
        }
        entries.remove(at);
        self.write_options(catalogue, &entries)?;
        Ok(Ok(found.projects))
    }
}

impl Store {
    /// The option catalogues, both or the one asked for, with what refers to
    /// each option. A document that cannot be read ends the read.
    pub fn browse_options(&self, out: &mut Snapshot<'_>, only: Option<Catalogue>) -> Result<(), Halt> {
        for (number, catalogue) in [Catalogue::Status, Catalogue::ProjectType].into_iter().enumerate() {
            if only.is_some_and(|only| only != catalogue) {
                continue;
            }
            let entries = entries(&self.conn, catalogue).map_err(|error| match error {
                PersistenceError::Sqlite(error) => Halt::Database(error),
                other => Halt::Database(rusqlite::Error::UserFunctionError(other.to_string().into())),
            })?;
            out.numbers(tag::CATALOGUE, &[number as i64])?;
            let mut row = self.conn.prepare("SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7")?;
            for entry in &entries {
                let found = references(&self.conn, catalogue, &entry.value)?;
                let mut rows = row.query(params![
                    entry.value,
                    entry.label,
                    entry.color,
                    found.projects,
                    found.new_projects,
                    found.projects_page,
                    found.project_defaults
                ])?;
                while let Some(row) = rows.next()? {
                    out.row(tag::OPTION, row)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
