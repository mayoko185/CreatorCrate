//! Native database-only management of an existing project's categories
//! (L3-D2, L3-R1): the category naming contract, the authoritative append of
//! a new category, display-name modification, disablement, complete-set
//! reorder, adjacent movement and the project's asset-browser preference.
//!
//! **Authority.** Every decision here is made inside the caller's one
//! generation-guarded `IMMEDIATE` transaction ([`Write`]) from the
//! catalogue as that transaction reads it: the project's existence and
//! archive state, the exact `(project_id, id)` category identity and the
//! current membership and order. Nothing an earlier request or snapshot read
//! is taken as a fact, and an append's position is calculated by the
//! inserting statement itself. Nothing here reads or touches a directory:
//! a disabled category is a catalogue change alone, and its project storage
//! may be unavailable.
//!
//! **Parity.** The decisions, their order and their field messages are the
//! application's (`src/services/asset-category-validation.js`,
//! `asset-browser-preference-service.js`
//! and the category management route's order of checks), so the web layer
//! can present a native refusal exactly as it presents its own. A display
//! name is trimmed as JavaScript's `String.prototype.trim` trims ([`js_trim`])
//! and measured in UTF-16 code units, as the application measures it; a
//! directory slug is checked in the application's order, with no length
//! limit of its own.
//!
//! **Relative movement** ([`Write::move_category`]). A move is decided and
//! applied in one transaction from the order that transaction reads: the
//! category's current neighbor in the direction is found and the two change
//! places. No order an earlier transaction read, and no shape the order has
//! now, is taken as evidence of what another request did, so two moves are
//! two decisions. Nothing here records a move's own effect, so a move whose
//! commit may have applied is never attempted again: its caller declines the
//! write owner's repetition after an uncertain commit
//! (`Continuation::retries_uncertain`), as for every unkeyed decision here.
//!
//! **Retained text.** A decision reads the texts of existing rows only where
//! it needs them, and never keeps a directory slug: a disabled category's
//! slug names no directory, so the naming contract bounds it by nothing but
//! the request that created it. A slug conflict is compared on SQLite's own
//! copy of each existing slug ([`Write::category_slug_available`]); a
//! reported row ([`CategoryRow`]) carries no slug; a display name, which the
//! naming contract bounds (at most [`DISPLAY_NAME_MAX_UNITS`] UTF-16 code
//! units, so at most [`DISPLAY_NAME_MAX_BYTES`] bytes), is read only by the
//! statement that reports it.

use rusqlite::{OptionalExtension, params};

use super::super::PersistenceError;
use super::super::records::Write;

/// The most UTF-16 code units a display name may have once trimmed.
pub const DISPLAY_NAME_MAX_UNITS: usize = 100;
/// The most UTF-8 bytes a display name the naming contract admits can have:
/// a UTF-16 code unit is at most 3 bytes (a surrogate pair, two units, is 4).
pub const DISPLAY_NAME_MAX_BYTES: usize = 3 * DISPLAY_NAME_MAX_UNITS;
/// The application's largest safe integer (`Number.MAX_SAFE_INTEGER`).
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub const DISPLAY_NAME_REQUIRED: &str = "Display name is required.";
pub const DISPLAY_NAME_TOO_LONG: &str = "Display name must be 100 characters or fewer.";
pub const REORDER_INCOMPLETE: &str = "Category order must contain every current project category exactly once.";
pub const REORDER_DUPLICATE: &str = "Reorder input must not contain duplicate IDs.";
pub const PREFERENCE_CATEGORY_ID: &str = "Category ID must be a positive integer.";
pub const PREFERENCE_VALUE: &str = "Preference must be inherit, all, or category:<positive integer>.";
pub const PREFERENCE_CATEGORY_FOREIGN: &str = "Category must exist and belong to this project.";
pub const PREFERENCE_CATEGORY_DISABLED: &str = "Disabled categories cannot be selected directly.";

/// The reserved device names a slug must not be, compared upper-cased.
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Whether `c` is removed by JavaScript's `String.prototype.trim`: the
/// ECMAScript WhiteSpace and LineTerminator code points. Not
/// `char::is_whitespace`, which also takes U+0085 and leaves U+FEFF.
fn js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// `text` trimmed as JavaScript's `String.prototype.trim` trims it.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(js_whitespace)
}

/// The length of `text` as JavaScript measures it: UTF-16 code units.
pub fn utf16_units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// A display name trimmed and validated as the application validates it
/// (`validateDisplayName`): the trimmed name, or its field message.
pub fn validate_display_name(raw: &str) -> Result<String, &'static str> {
    let name = js_trim(raw);
    match utf16_units(name) {
        0 => Err(DISPLAY_NAME_REQUIRED),
        units if units > DISPLAY_NAME_MAX_UNITS => Err(DISPLAY_NAME_TOO_LONG),
        _ => Ok(name.to_owned()),
    }
}

/// Whether `slug` is lowercase alphanumeric segments separated by single
/// hyphens (`^[a-z0-9]+(?:-[a-z0-9]+)*$`).
fn slug_pattern(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .split('-')
            .all(|segment| !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// A directory slug validated as the application validates it
/// (`validateDirectorySlug`), in its order: `None` when valid, otherwise its
/// field message. No length limit: the application has none.
pub fn validate_directory_slug(slug: &str) -> Option<&'static str> {
    if slug.is_empty() {
        return Some("Directory slug is required.");
    }
    if slug.contains('\0') {
        return Some("Directory slug must not contain NUL characters.");
    }
    if slug.chars().any(|c| c <= '\u{1f}') {
        return Some("Directory slug must not contain control characters.");
    }
    if slug.contains('/') || slug.contains('\\') {
        return Some("Directory slug must not contain path separators.");
    }
    if slug == "." || slug == ".." {
        return Some("Directory slug must not be \".\" or \"..\".");
    }
    let bytes = slug.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    if slug.starts_with('/') || slug.starts_with('\\') || drive {
        return Some("Directory slug must not be an absolute path.");
    }
    if js_trim(slug) != slug {
        return Some("Directory slug must not have leading or trailing spaces.");
    }
    if slug.ends_with('.') {
        return Some("Directory slug must not end with a dot.");
    }
    // Compared one character at a time, copying nothing of a slug of any
    // length: the whole string's case mapping wherever the result can be
    // ASCII (the only context-dependent mapping, a final capital sigma's
    // lower case, yields none, and upper case depends on no context).
    if slug.chars().flat_map(char::to_lowercase).eq("project.json".chars()) {
        return Some("Directory slug must not be \"project.json\".");
    }
    if RESERVED_DEVICE_NAMES
        .iter()
        .any(|name| slug.chars().flat_map(char::to_uppercase).eq(name.chars()))
    {
        return Some("Directory slug must not be a reserved device name.");
    }
    if !slug_pattern(slug) {
        return Some("Directory slug must be lowercase alphanumeric segments separated by single hyphens.");
    }
    None
}

/// One field-specific validation message, named as the application names
/// the field (`displayName`, `directorySlug`, `orderedCategoryIds`,
/// `categoryId`, `value`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: &'static str,
    pub message: &'static str,
}

/// A category's display name and directory slug validated together, as
/// `validateCategoryInput` validates them: the trimmed name and the slug
/// exactly as submitted (a valid slug has nothing to normalize). Only
/// [`ValidCategory::new`] makes one, so an insertion never takes
/// unvalidated values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidCategory {
    display_name: String,
    directory_slug: String,
}

impl ValidCategory {
    /// Every field's message at once, display name first, as the
    /// application reports them.
    pub fn new(display_name: &str, directory_slug: &str) -> Result<ValidCategory, Vec<FieldError>> {
        let name = validate_display_name(display_name);
        let slug = validate_directory_slug(directory_slug);
        let mut errors = Vec::new();
        if let Err(message) = &name {
            errors.push(FieldError {
                field: "displayName",
                message,
            });
        }
        if let Some(message) = slug {
            errors.push(FieldError {
                field: "directorySlug",
                message,
            });
        }
        match name {
            Ok(display_name) if errors.is_empty() => Ok(ValidCategory {
                display_name,
                directory_slug: directory_slug.to_owned(),
            }),
            _ => Err(errors),
        }
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn directory_slug(&self) -> &str {
        &self.directory_slug
    }
}

/// A `project_asset_categories` row as category management reports it: its
/// exact identity, display name, position and enabled state. Never its
/// directory slug, which no catalogue decision changes and which a disabled
/// category may have of any length (see "Retained text").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryRow {
    pub id: i64,
    pub project_id: i64,
    pub display_name: String,
    pub display_order: i64,
    pub enabled: bool,
}

const ROW_COLUMNS: &str = "id, project_id, display_name, display_order, enabled";

fn category_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CategoryRow> {
    Ok(CategoryRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        display_name: row.get(2)?,
        display_order: row.get(3)?,
        enabled: row.get(4)?,
    })
}

/// A definitive business refusal of a catalogue decision. Nothing of the
/// refused decision is written; an infrastructure failure is never one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    ProjectNotFound,
    ProjectArchived,
    CategoryNotFound,
    /// Field-specific validation messages.
    Invalid(Vec<FieldError>),
    /// Another category of the project has the slug, compared as the
    /// application compares it (JavaScript lower case, and the catalogue's
    /// own case-insensitive unique index).
    SlugTaken,
}

impl Refused {
    pub fn code(&self) -> &'static str {
        match self {
            Refused::ProjectNotFound => "project_not_found",
            Refused::ProjectArchived => "project_archived",
            Refused::CategoryNotFound => "category_not_found",
            Refused::Invalid(_) => "invalid",
            Refused::SlugTaken => "slug_taken",
        }
    }

    fn invalid(field: &'static str, message: &'static str) -> Refused {
        Refused::Invalid(vec![FieldError { field, message }])
    }
}

/// The application's directory-slug conflict message for the slug field.
pub const SLUG_TAKEN_MESSAGE: &str = "A category with this directory slug already exists in this project.";

/// What a catalogue decision established: its committed value or its
/// refusal.
pub type Decided<T> = Result<T, Refused>;

/// A renamed category, and whether its name actually changed (the
/// application records its activity only then).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub category: CategoryRow,
    pub changed: bool,
}

/// A complete-set reorder: how many categories it ordered and whether the
/// order changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reordered {
    pub count: usize,
    pub changed: bool,
}

/// The direction of an adjacent move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

impl Direction {
    pub fn parse(text: &str) -> Option<Direction> {
        match text {
            "up" => Some(Direction::Up),
            "down" => Some(Direction::Down),
            _ => None,
        }
    }
}

/// What a move established: whether the category changed places with a
/// neighbor. At the boundary it changes no position (the application still
/// rewrites the order contiguously).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub changed: bool,
    /// The categories of the project, whose order was rewritten.
    pub count: usize,
}

/// The stored project preference, as the application normalizes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPreference {
    pub mode: String,
    pub category_id: Option<i64>,
}

/// A submitted project preference value, parsed as
/// `parseProjectPreferenceValue` parses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreferenceValue {
    Inherit,
    All,
    Category(i64),
}

impl PreferenceValue {
    /// `inherit`, `all` or `category:<positive safe integer>`; otherwise
    /// the field message the application reports.
    pub fn parse(value: &str) -> Result<PreferenceValue, FieldError> {
        match value {
            "inherit" => return Ok(PreferenceValue::Inherit),
            "all" => return Ok(PreferenceValue::All),
            _ => {}
        }
        let Some(raw) = value.strip_prefix("category:") else {
            return Err(FieldError {
                field: "value",
                message: PREFERENCE_VALUE,
            });
        };
        let id_error = FieldError {
            field: "categoryId",
            message: PREFERENCE_CATEGORY_ID,
        };
        let canonical = raw.as_bytes().first().is_some_and(|b| (b'1'..=b'9').contains(b)) && raw.bytes().all(|b| b.is_ascii_digit());
        if !canonical {
            return Err(id_error);
        }
        // `Number(raw)` is a safe integer only while the digits are at most
        // `Number.MAX_SAFE_INTEGER`, where it is exact.
        match raw.parse::<i64>() {
            Ok(id) if id <= MAX_SAFE_INTEGER => Ok(PreferenceValue::Category(id)),
            _ => Err(id_error),
        }
    }
}

fn unique_slug_conflict(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, Some(message))
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                && message.contains("project_asset_categories")
    )
}

impl Write<'_> {
    /// Whether project `project_id` exists and may be changed, as the
    /// application decides it (`requireMutableProject`).
    fn mutable_project(&self, project_id: i64) -> Result<Decided<()>, PersistenceError> {
        Ok(match self.catalogue_project(project_id)? {
            None => Err(Refused::ProjectNotFound),
            Some(project) if project.archived => Err(Refused::ProjectArchived),
            Some(_) => Ok(()),
        })
    }

    /// Whether category `id` of `project_id`, with its exact identity, is
    /// enabled; `None` if it does not exist. Reads no text of the row.
    fn category_enabled(&self, project_id: i64, id: i64) -> Result<Option<bool>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT enabled FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Whether no category of `project_id` has the slug of `category`,
    /// compared as the application compares it (`assertNoLocalSlugConflict`:
    /// JavaScript lower case of each existing slug). Each existing slug is
    /// compared on the statement's own copy of it, lower-cased one character
    /// at a time, so the check copies no existing slug, whatever its length
    /// and however many categories the project has. A valid slug is ASCII
    /// lower case, its own lower case, and character by character is the
    /// whole string's lower case wherever the result can be ASCII: the only
    /// lower-casing that depends on context, a final capital sigma, yields
    /// none.
    pub fn category_slug_available(&self, project_id: i64, category: &ValidCategory) -> Result<bool, PersistenceError> {
        let wanted = category.directory_slug();
        let mut statement = self
            .conn
            .prepare("SELECT directory_slug FROM project_asset_categories WHERE project_id = ?1")?;
        let mut rows = statement.query([project_id])?;
        while let Some(row) = rows.next()? {
            let existing = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
            if existing.chars().flat_map(char::to_lowercase).eq(wanted.chars()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Appends `category` to `project_id` as a disabled category: the
    /// project must exist and not be archived, and no category of it may
    /// have the slug. Its position follows the last one the inserting
    /// statement itself finds (0 for the first category). Database-only.
    pub fn append_disabled_category(
        &self,
        project_id: i64,
        category: &ValidCategory,
    ) -> Result<Decided<CategoryRow>, PersistenceError> {
        self.append_category(project_id, category, false)
    }

    /// [`Write::append_disabled_category`] with an explicit enabled state.
    /// An enabled category has a directory, so only the persistence of an
    /// authorized physical creation chain may append one: no request path
    /// reaches this with `enabled` set.
    pub(in crate::persistence) fn append_category(
        &self,
        project_id: i64,
        category: &ValidCategory,
        enabled: bool,
    ) -> Result<Decided<CategoryRow>, PersistenceError> {
        if let Err(refused) = self.mutable_project(project_id)? {
            return Ok(Err(refused));
        }
        if !self.category_slug_available(project_id, category)? {
            return Ok(Err(Refused::SlugTaken));
        }
        let inserted = self.conn.query_row(
            &format!(
                "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (?1, ?2, ?3,
                     (SELECT COALESCE(MAX(display_order) + 1, 0) FROM project_asset_categories WHERE project_id = ?1),
                     ?4)
                 RETURNING {ROW_COLUMNS}"
            ),
            params![project_id, category.display_name(), category.directory_slug(), enabled],
            category_row,
        );
        match inserted {
            Ok(row) => Ok(Ok(row)),
            // The catalogue's own case-insensitive slug index: a failed
            // statement changes nothing of the transaction.
            Err(error) if unique_slug_conflict(&error) => Ok(Err(Refused::SlugTaken)),
            Err(error) => Err(error.into()),
        }
    }

    /// Sets the display name of category `id` of `project_id` from the
    /// submitted `raw` name, trimmed and validated first, as `editDisplayName`
    /// does: the name, then the project, then the category. The slug, order,
    /// enabled state and directory are unchanged.
    pub fn rename_category(&self, project_id: i64, id: i64, raw: &str) -> Result<Decided<Changed>, PersistenceError> {
        let name = match validate_display_name(raw) {
            Ok(name) => name,
            Err(message) => return Ok(Err(Refused::invalid("displayName", message))),
        };
        if let Err(refused) = self.mutable_project(project_id)? {
            return Ok(Err(refused));
        }
        // Whether the stored name differs, byte for byte, compared by the
        // statement: no text of the row is read before the update.
        let Some(changed) = self
            .conn
            .query_row(
                "SELECT display_name IS NOT ?1 COLLATE BINARY FROM project_asset_categories
                 WHERE project_id = ?2 AND id = ?3",
                params![name, project_id, id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
        else {
            return Ok(Err(Refused::CategoryNotFound));
        };
        let category = self.conn.query_row(
            &format!(
                "UPDATE project_asset_categories SET display_name = ?1, updated_at = datetime('now')
                 WHERE project_id = ?2 AND id = ?3 RETURNING {ROW_COLUMNS}"
            ),
            params![name, project_id, id],
            category_row,
        )?;
        Ok(Ok(Changed { category, changed }))
    }

    /// Disables category `id` of `project_id`, as `setEnabled(false)` does:
    /// the project, then the category. Its directory and contents, its
    /// slug, order and a stored preference naming it are unchanged (the
    /// preference's effective fallback is the reader's).
    pub fn disable_category(&self, project_id: i64, id: i64) -> Result<Decided<Changed>, PersistenceError> {
        if let Err(refused) = self.mutable_project(project_id)? {
            return Ok(Err(refused));
        }
        let Some(changed) = self.category_enabled(project_id, id)? else {
            return Ok(Err(Refused::CategoryNotFound));
        };
        let category = self.conn.query_row(
            &format!(
                "UPDATE project_asset_categories SET enabled = 0, updated_at = datetime('now')
                 WHERE project_id = ?1 AND id = ?2 RETURNING {ROW_COLUMNS}"
            ),
            params![project_id, id],
            category_row,
        )?;
        Ok(Ok(Changed { category, changed }))
    }

    /// Orders every category of `project_id` as `ordered` lists them,
    /// positions `0..n`, as `reorder` does: a duplicate first, then the
    /// project, then the complete set against the current membership. The
    /// set is checked one identifier at a time, so beside `ordered` the check
    /// holds one sorted copy of it. Nothing is written before the set is
    /// proven complete.
    pub fn reorder_categories(&self, project_id: i64, ordered: &[i64]) -> Result<Decided<Reordered>, PersistenceError> {
        let mut sorted = ordered.to_vec();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Ok(Err(Refused::invalid("orderedCategoryIds", REORDER_DUPLICATE)));
        }
        drop(sorted);
        if let Err(refused) = self.mutable_project(project_id)? {
            return Ok(Err(refused));
        }
        let incomplete = || Ok(Err(Refused::invalid("orderedCategoryIds", REORDER_INCOMPLETE)));
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM project_asset_categories WHERE project_id = ?1",
            [project_id],
            |row| row.get(0),
        )?;
        if usize::try_from(count).ok() != Some(ordered.len()) {
            return incomplete();
        }
        // Distinct, as many as the project has, and each the project's: the
        // exact current membership.
        let mut member = self
            .conn
            .prepare("SELECT 1 FROM project_asset_categories WHERE project_id = ?1 AND id = ?2")?;
        for id in ordered {
            self.check_interrupted()?;
            if member.query_row(params![project_id, id], |_| Ok(())).optional()?.is_none() {
                return incomplete();
            }
        }
        let mut changed = false;
        {
            let mut current = self
                .conn
                .prepare("SELECT id FROM project_asset_categories WHERE project_id = ?1 ORDER BY display_order, id")?;
            let mut rows = current.query([project_id])?;
            let mut index = 0;
            while let Some(row) = rows.next()? {
                if ordered.get(index) != Some(&row.get::<_, i64>(0)?) {
                    changed = true;
                    break;
                }
                index += 1;
            }
        }
        // The application's reorder leaves `updated_at` as it is.
        let mut position = self
            .conn
            .prepare("UPDATE project_asset_categories SET display_order = ?1 WHERE project_id = ?2 AND id = ?3")?;
        for (index, id) in ordered.iter().enumerate() {
            self.check_interrupted()?;
            if position.execute(params![index as i64, project_id, id])? != 1 {
                return Err(PersistenceError::Conflict(format!("category {id} changed while it was reordered")));
            }
        }
        Ok(Ok(Reordered {
            count: ordered.len(),
            changed,
        }))
    }

    /// Moves category `id` of `project_id` one place `direction` in the order
    /// this transaction reads (see "Relative movement" in the module
    /// documentation), in the move route's order of checks: the project, then
    /// the category's membership, then the archive state. The category and
    /// its neighbor in the direction change places and every position is
    /// rewritten contiguously from 0, as the application's move does through
    /// its complete-set reorder; at the boundary, with no neighbor, the order
    /// is rewritten unchanged.
    pub fn move_category(&self, project_id: i64, id: i64, direction: Direction) -> Result<Decided<Moved>, PersistenceError> {
        let Some(project) = self.catalogue_project(project_id)? else {
            return Ok(Err(Refused::ProjectNotFound));
        };
        let Some(order) = self
            .conn
            .query_row(
                "SELECT display_order FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(Err(Refused::CategoryNotFound));
        };
        if project.archived {
            return Ok(Err(Refused::ProjectArchived));
        }
        let neighbor = match direction {
            Direction::Up => self.conn.query_row(
                "SELECT id FROM project_asset_categories
                 WHERE project_id = ?1 AND (display_order < ?2 OR (display_order = ?2 AND id < ?3))
                 ORDER BY display_order DESC, id DESC LIMIT 1",
                params![project_id, order, id],
                |row| row.get(0),
            ),
            Direction::Down => self.conn.query_row(
                "SELECT id FROM project_asset_categories
                 WHERE project_id = ?1 AND (display_order > ?2 OR (display_order = ?2 AND id > ?3))
                 ORDER BY display_order, id LIMIT 1",
                params![project_id, order, id],
                |row| row.get(0),
            ),
        }
        .optional()?;
        let count = self.rewrite_order(project_id, neighbor.map(|neighbor| (id, neighbor)))?;
        Ok(Ok(Moved {
            changed: neighbor.is_some(),
            count,
        }))
    }

    /// Rewrites every position of `project_id` contiguously from 0 in the
    /// current order, with the two categories of `exchange` (adjacent in it)
    /// changing places; how many there are. One statement: the ranks are
    /// computed before any row changes.
    fn rewrite_order(&self, project_id: i64, exchange: Option<(i64, i64)>) -> Result<usize, PersistenceError> {
        let (a, b) = exchange.unwrap_or((0, 0));
        Ok(self.conn.execute(
            "WITH keyed AS MATERIALIZED (
                 SELECT id, display_order AS o FROM project_asset_categories WHERE project_id = ?1
             ),
             swapped AS (
                 SELECT k.id,
                     CASE k.id WHEN ?2 THEN (SELECT o FROM keyed WHERE id = ?3)
                               WHEN ?3 THEN (SELECT o FROM keyed WHERE id = ?2) ELSE k.o END AS o,
                     CASE k.id WHEN ?2 THEN ?3 WHEN ?3 THEN ?2 ELSE k.id END AS tie
                 FROM keyed AS k
             ),
             ranked AS MATERIALIZED (
                 SELECT id, ROW_NUMBER() OVER (ORDER BY o, tie) - 1 AS position FROM swapped
             )
             UPDATE project_asset_categories SET display_order = ranked.position
             FROM ranked WHERE project_asset_categories.id = ranked.id AND project_asset_categories.project_id = ?1",
            params![project_id, a, b],
        )?)
    }

    /// Stores the project preference `value` (already parsed, or its field
    /// message), in the preference route's order: the project, its archive
    /// state, the value, then a named category's identity and enabled state.
    /// `inherit` and `all` need no category; a category must be the project's
    /// and enabled. Database-only; nothing global changes.
    pub fn set_project_preference(
        &self,
        project_id: i64,
        value: Result<PreferenceValue, FieldError>,
    ) -> Result<Decided<StoredPreference>, PersistenceError> {
        if let Err(refused) = self.mutable_project(project_id)? {
            return Ok(Err(refused));
        }
        let value = match value {
            Ok(value) => value,
            Err(error) => return Ok(Err(Refused::Invalid(vec![error]))),
        };
        let (mode, category) = match value {
            PreferenceValue::Inherit => ("inherit", None),
            PreferenceValue::All => ("all", None),
            PreferenceValue::Category(id) => {
                match self.category_enabled(project_id, id)? {
                    None => return Ok(Err(Refused::invalid("categoryId", PREFERENCE_CATEGORY_FOREIGN))),
                    Some(false) => return Ok(Err(Refused::invalid("categoryId", PREFERENCE_CATEGORY_DISABLED))),
                    Some(true) => {}
                }
                ("category", Some(id))
            }
        };
        let stored = self.conn.query_row(
            "INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET
                 default_category_mode = excluded.default_category_mode,
                 default_category_id = excluded.default_category_id,
                 updated_at = datetime('now')
             RETURNING default_category_mode, default_category_id",
            params![project_id, mode, category],
            |row| {
                let mode: String = row.get(0)?;
                let id: Option<i64> = row.get(1)?;
                Ok(StoredPreference {
                    category_id: if mode == "category" { id } else { None },
                    mode,
                })
            },
        )?;
        Ok(Ok(stored))
    }
}

#[cfg(test)]
pub(crate) mod tests;
