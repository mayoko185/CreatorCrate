//! The default asset categories: the list a new project's categories are
//! copied from. No project's own category refers to it, so nothing here ever
//! reaches one, and none has a directory: every decision concerns the
//! database alone.
//!
//! Each is decided and written in the caller's one transaction, in the
//! application's own order of checks and with its messages. A slug is unique
//! but for case, which the table's own index decides. An edit applies only to
//! the details it was made from, compared exactly. The settings that name a
//! category by its slug are not rewritten when it is deleted: they then name
//! none, and the deletion tells that they do.

use rusqlite::{OptionalExtension, params};

use super::PersistenceError;
use super::category::ledger::{CATEGORY_INVALID, CATEGORY_SLUG_TAKEN};
use super::category::management::{FieldError, ValidCategory};
use super::creation::{Claims, Decided, FieldMessage, Refusal};
use super::records::Write;
use super::settings::{BROWSER_DEFAULT_KEY, PREVIEW_CATEGORY_KEY};

pub const NOT_FOUND: &str = "category_not_found";
/// The category's details are no longer those the edit was made from.
pub const STALE: &str = "CATEGORY_DETAILS_STALE";
/// The order does not name every category exactly once.
pub const ORDER_INVALID: &str = "CATEGORY_ORDER_INVALID";
const SLUG_TAKEN_MESSAGE: &str = "A category with this directory slug already exists.";
/// The longest slug a decision repeats. A longer one, which can name no
/// directory, is stored and compared but not told.
pub const SLUG_BYTES: usize = 1600;

/// An `asset_category_defaults` row as a decision reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultCategory {
    pub id: i64,
    pub display_name: String,
    pub directory_slug: Option<String>,
    pub enabled: bool,
}

/// A deleted category, and which settings named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub category: DefaultCategory,
    pub browser_default: bool,
    pub preview_category: bool,
}

pub(super) const COLUMNS: &str = "c.id, c.display_name, c.directory_slug, c.enabled";

pub(super) fn category_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DefaultCategory> {
    let slug = row.get_ref(2)?.as_str()?;
    Ok(DefaultCategory {
        id: row.get(0)?,
        display_name: row.get(1)?,
        directory_slug: (slug.len() <= SLUG_BYTES).then(|| slug.to_owned()),
        enabled: row.get(3)?,
    })
}

fn invalid(errors: Vec<FieldError>) -> Refusal {
    let fields = errors.into_iter().map(|error| FieldMessage { field: error.field, message: error.message.to_owned() });
    Refusal { code: CATEGORY_INVALID, fields: fields.collect() }
}

fn slug_taken(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, Some(message))
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE && message.contains("asset_category_defaults")
    )
}

/// What a statement that sets a slug wrote, or that another has it.
fn unique<T>(written: rusqlite::Result<T>) -> Result<Decided<T>, PersistenceError> {
    match written {
        Ok(written) => Ok(Ok(written)),
        Err(error) if slug_taken(&error) => Ok(Err(Refusal::field(CATEGORY_SLUG_TAKEN, "directorySlug", SLUG_TAKEN_MESSAGE))),
        Err(error) => Err(error.into()),
    }
}

impl Write<'_> {
    /// Adds a category after every other.
    pub fn add_default_category(&self, name: &str, slug: &str, enabled: bool) -> Result<Decided<DefaultCategory>, PersistenceError> {
        let category = match ValidCategory::new(name, slug) {
            Ok(category) => category,
            Err(errors) => return Ok(Err(invalid(errors))),
        };
        unique(self.conn.query_row(
            "INSERT INTO asset_category_defaults (display_name, directory_slug, display_order, enabled)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(display_order) + 1, 0) FROM asset_category_defaults), ?3)
             RETURNING id, display_name, directory_slug, enabled",
            params![category.display_name(), category.directory_slug(), enabled],
            category_row,
        ))
    }

    /// Records the category `id` as what the operation of `claims` created.
    pub fn record_created_default_category(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO asset_category_default_creation_operations (category_id, operation_id) VALUES (?1, ?2)",
            params![id, claims.operation_id()],
        )?;
        Ok(())
    }

    fn has_default_category(&self, id: i64) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row("SELECT 1 FROM asset_category_defaults WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
    }

    /// Gives the category `id` another name and slug, if it still has those
    /// of `reviewed`, compared exactly: a change of case alone is a change.
    pub fn edit_default_category(&self, id: i64, name: &str, slug: &str, reviewed: [&str; 2]) -> Result<Decided<()>, PersistenceError> {
        let category = match ValidCategory::new(name, slug) {
            Ok(category) => category,
            Err(errors) => return Ok(Err(invalid(errors))),
        };
        let written = unique(self.conn.execute(
            "UPDATE asset_category_defaults SET display_name = ?2, directory_slug = ?3, updated_at = datetime('now')
             WHERE id = ?1 AND display_name = ?4 COLLATE BINARY AND directory_slug = ?5 COLLATE BINARY",
            params![id, category.display_name(), category.directory_slug(), reviewed[0], reviewed[1]],
        ))?;
        Ok(match written {
            Ok(0) => Err(Refusal::code(if self.has_default_category(id)? { STALE } else { NOT_FOUND })),
            Ok(_) => Ok(()),
            Err(refusal) => Err(refusal),
        })
    }

    pub fn enable_default_category(&self, id: i64, enabled: bool) -> Result<Decided<()>, PersistenceError> {
        let written = self
            .conn
            .execute("UPDATE asset_category_defaults SET enabled = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, enabled])?;
        Ok(if written == 1 { Ok(()) } else { Err(Refusal::code(NOT_FOUND)) })
    }

    /// Orders the categories as `ordered` lists them, which must be all of
    /// them, once each.
    pub fn reorder_default_categories(&self, ordered: &[i64]) -> Result<Decided<usize>, PersistenceError> {
        let refused = |message| Ok(Err(Refusal::field(ORDER_INVALID, "orderedCategoryIds", message)));
        let mut sorted = ordered.to_vec();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return refused("Global category order must not contain duplicate IDs.");
        }
        let mut current = self.conn.prepare("SELECT id FROM asset_category_defaults ORDER BY id")?;
        let mut rows = current.query([])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            if sorted.get(count) != Some(&row.get::<_, i64>(0)?) {
                return refused("Global category order must contain every current global category exactly once.");
            }
            count += 1;
        }
        if count != sorted.len() {
            return refused("Global category order must contain every current global category exactly once.");
        }
        let mut position = self.conn.prepare("UPDATE asset_category_defaults SET display_order = ?1 WHERE id = ?2")?;
        for (at, id) in ordered.iter().enumerate() {
            self.check_interrupted()?;
            position.execute(params![at as i64, id])?;
        }
        Ok(Ok(count))
    }

    /// Deletes the category `id`; the others keep their positions.
    pub fn delete_default_category(&self, id: i64) -> Result<Decided<Deleted>, PersistenceError> {
        let found = self
            .conn
            .query_row(
                &format!(
                    "SELECT {COLUMNS},
                         c.directory_slug = COALESCE((SELECT value FROM app_meta WHERE key = ?2), 'all') COLLATE BINARY,
                         COALESCE(c.directory_slug = (SELECT value FROM app_meta WHERE key = ?3) COLLATE BINARY, 0)
                     FROM asset_category_defaults c WHERE c.id = ?1"
                ),
                params![id, BROWSER_DEFAULT_KEY, PREVIEW_CATEGORY_KEY],
                |row| Ok(Deleted { category: category_row(row)?, browser_default: row.get(4)?, preview_category: row.get(5)? }),
            )
            .optional()?;
        let Some(deleted) = found else { return Ok(Err(Refusal::code(NOT_FOUND))) };
        self.conn.execute("DELETE FROM asset_category_defaults WHERE id = ?1", [id])?;
        Ok(Ok(deleted))
    }
}

#[cfg(test)]
mod tests;
