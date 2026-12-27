//! What the database alone knows of the Watermarks: their catalogue and
//! names, which one is chosen by default, and the scale maps. Their files,
//! and every record that says what a file holds, are not decided here: a
//! Watermark is told as its last scan recorded it, and a default is only a
//! chosen id, whose file the application examines before it offers it.
//!
//! **The canonical scale map** is the one whose `system_key` is
//! [`CANONICAL_KEY`], which every Watermark run uses. It can be changed but
//! not deleted; no other is used by anything but a preset that refers to it.

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, params};

use super::category::management::{MAX_SAFE_INTEGER, js_trim, utf16_units};
use super::creation::{Decided, Refusal};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::presets::{self, text};
use crate::reads::snapshot::{Halt, Snapshot};

pub const DEFAULT_KEY: &str = "processing.watermark.default_id";
pub const CANONICAL_KEY: &str = "reference-watermark-scale-map";

const NOT_FOUND: &str = "WATERMARK_NOT_FOUND";
const MAP_NOT_FOUND: &str = "SCALE_MAP_NOT_FOUND";
/// The stored definition of a scale map is none.
const MAP_INVALID: &str = "SCALE_MAP_INVALID";
/// The most UTF-16 code units of a name.
const NAME_UNITS: usize = 200;

/// The records of these reads, after the preset reads' own.
pub mod tag {
    /// A scale map: id, name, system key, created, updated, and its
    /// definition as JSON text, or null for one that is stored invalid.
    pub const SCALE_MAP: u8 = 65;
    /// A Watermark: id, name, width, height, created, updated, the path of
    /// its discovered source and whether that was present at the last scan.
    pub const WATERMARK: u8 = 66;
    /// The chosen default Watermark's id, or null.
    pub const DEFAULT: u8 = 67;
}

/// A scale map as a decision reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScaleMap {
    pub id: i64,
    pub entries: i64,
}

/// A trimmed name, if it can be one.
fn valid_name(submitted: &str) -> Option<&str> {
    let name = js_trim(submitted);
    let valid = !name.is_empty() && utf16_units(name) <= NAME_UNITS && !name.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}');
    valid.then_some(name)
}

/// What a write of a name did, or that another has it.
fn unique<T>(written: rusqlite::Result<T>, taken: impl FnOnce() -> Refusal) -> Result<Decided<T>, PersistenceError> {
    match written {
        Ok(written) => Ok(Ok(written)),
        Err(rusqlite::Error::SqliteFailure(failure, _)) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => {
            Ok(Err(taken()))
        }
        Err(error) => Err(error.into()),
    }
}

/// A definition as it is stored, and how many entries it has.
fn definition(submitted: &str) -> Result<(String, i64), presets::Problem> {
    let entries = presets::scale_map(text::accepts(submitted))?;
    Ok((presets::scale_map_text(&entries), i64::try_from(entries.len()).unwrap_or(i64::MAX)))
}

/// A stored definition, likewise; none is as large as one that is refused here.
fn stored_definition(stored: &str) -> Option<String> {
    if stored.len() > super::presets::CONFIG_BYTES { None } else { definition(stored).ok().map(|(text, _)| text) }
}

/// The id the stored default names, if it is one.
fn chosen(stored: &str) -> Option<i64> {
    let decimal = !stored.starts_with('0') && !stored.is_empty() && stored.bytes().all(|byte| byte.is_ascii_digit());
    stored.parse().ok().filter(|id| decimal && (1..=MAX_SAFE_INTEGER).contains(id))
}

fn missing() -> Refusal {
    Refusal::field(NOT_FOUND, "watermarkId", "Watermark not found.")
}

impl Write<'_> {
    /// Gives the Watermark `id` another name.
    pub fn rename_watermark(&self, id: i64, name: &str) -> Result<Decided<()>, PersistenceError> {
        if self.conn.query_row("SELECT 1 FROM watermarks WHERE id = ?1", [id], |_| Ok(())).optional()?.is_none() {
            return Ok(Err(missing()));
        }
        let Some(name) = valid_name(name) else {
            return Ok(Err(Refusal::field("INVALID_WATERMARK_NAME", "displayName", "Watermark display name is invalid.")));
        };
        let written =
            self.conn.execute("UPDATE watermarks SET display_name = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, name]);
        let taken =
            || Refusal::field("WATERMARK_NAME_CONFLICT", "displayName", "A Watermark with that display name already exists.");
        Ok(unique(written, taken)?.map(drop))
    }

    /// Chooses the Watermark `id` as the default, or none; whether that is
    /// another choice than before. One whose source the last scan did not
    /// find cannot be chosen.
    pub fn choose_watermark(&self, id: Option<i64>) -> Result<Decided<bool>, PersistenceError> {
        let Some(id) = id else {
            return Ok(Ok(self.conn.execute("DELETE FROM app_meta WHERE key = ?1", [DEFAULT_KEY])? > 0));
        };
        let present = self
            .conn
            .query_row("SELECT 1 FROM watermarks WHERE id = ?1 AND (source_relative_path IS NULL OR source_present = 1)", [id], |_| Ok(()))
            .optional()?;
        if present.is_none() {
            return Ok(Err(missing()));
        }
        Ok(Ok(self.change_meta(DEFAULT_KEY, &id.to_string(), None)?))
    }

    /// The stored definition of the scale map `id`, or of the canonical one.
    fn stored_scale_map(&self, id: Option<i64>) -> Result<Decided<(i64, String)>, PersistenceError> {
        let read = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
        let found = match id {
            Some(id) => self.conn.query_row("SELECT id, definition_json FROM watermark_scale_maps WHERE id = ?1", [id], read),
            None => {
                self.conn.query_row("SELECT id, definition_json FROM watermark_scale_maps WHERE system_key = ?1", [CANONICAL_KEY], read)
            }
        };
        let message = if id.is_none() { "Canonical scale map not found." } else { "Scale map not found." };
        Ok(found.optional()?.ok_or_else(|| Refusal::field(MAP_NOT_FOUND, "id", message)))
    }

    /// Gives the scale map `id`, or the canonical one, another definition;
    /// whether it means anything else than the one it had.
    pub fn replace_scale_map(&self, id: Option<i64>, submitted: &str) -> Result<Decided<(ScaleMap, bool)>, PersistenceError> {
        let (id, stored) = match self.stored_scale_map(id)? {
            Ok(found) => found,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (text, entries) = match definition(submitted) {
            Ok(definition) => definition,
            Err(problem) => return Ok(Err(Refusal::field(problem.code, "definition", problem.message))),
        };
        let Some(stored) = stored_definition(&stored) else {
            return Ok(Err(Refusal::field(MAP_INVALID, "definition", "Stored scale map definition is invalid.")));
        };
        let changed = stored != text;
        if changed {
            self.conn.execute(
                "UPDATE watermark_scale_maps SET definition_json = ?2, updated_at = datetime('now') WHERE id = ?1",
                params![id, text],
            )?;
        }
        Ok(Ok((ScaleMap { id, entries }, changed)))
    }

    /// Adds a scale map of a name and a definition.
    pub fn add_scale_map(&self, name: &str, submitted: &str) -> Result<Decided<ScaleMap>, PersistenceError> {
        let Some(name) = valid_name(name) else { return Ok(Err(invalid_map_name())) };
        let (text, entries) = match definition(submitted) {
            Ok(definition) => definition,
            Err(problem) => return Ok(Err(Refusal::field(problem.code, "definition", problem.message))),
        };
        let written = self.conn.execute("INSERT INTO watermark_scale_maps (display_name, definition_json) VALUES (?1, ?2)", params![name, text]);
        Ok(unique(written, map_name_taken)?.map(|_| ScaleMap { id: self.conn.last_insert_rowid(), entries }))
    }

    /// Gives the scale map `id` another name.
    pub fn rename_scale_map(&self, id: i64, name: &str) -> Result<Decided<()>, PersistenceError> {
        if let Err(refusal) = self.stored_scale_map(Some(id))? {
            return Ok(Err(refusal));
        }
        let Some(name) = valid_name(name) else { return Ok(Err(invalid_map_name())) };
        let written = self
            .conn
            .execute("UPDATE watermark_scale_maps SET display_name = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, name]);
        Ok(unique(written, map_name_taken)?.map(drop))
    }

    /// Deletes the scale map `id`, unless something uses it.
    pub fn delete_scale_map(&self, id: i64) -> Result<Decided<()>, PersistenceError> {
        if let Err(refusal) = self.stored_scale_map(Some(id))? {
            return Ok(Err(refusal));
        }
        let used: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM watermark_scale_maps WHERE id = ?1 AND system_key IS NOT NULL)
                 OR EXISTS (SELECT 1 FROM processing_presets WHERE scale_map_id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if used {
            return Ok(Err(Refusal::field("SCALE_MAP_IN_USE", "id", "The scale map is in use and cannot be deleted.")));
        }
        self.conn.execute("DELETE FROM watermark_scale_maps WHERE id = ?1", [id])?;
        Ok(Ok(()))
    }
}

fn invalid_map_name() -> Refusal {
    Refusal::field("INVALID_SCALE_MAP_NAME", "displayName", "Scale map display name is invalid.")
}

fn map_name_taken() -> Refusal {
    Refusal::field("SCALE_MAP_NAME_CONFLICT", "displayName", "A scale map with that display name already exists.")
}

impl Store {
    /// Every scale map by name, or only the canonical one.
    pub fn browse_scale_maps(&self, out: &mut Snapshot<'_>, canonical: bool) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(
            "SELECT id, display_name, system_key, created_at, updated_at, definition_json FROM watermark_scale_maps
             WHERE ?1 IS NULL OR system_key = ?1 ORDER BY display_name COLLATE NOCASE ASC, id ASC",
        )?;
        let mut rows = statement.query([canonical.then_some(CANONICAL_KEY)])?;
        while let Some(row) = rows.next()? {
            let stored = stored_definition(row.get_ref(5)?.as_str().map_err(rusqlite::Error::from)?);
            let text = stored.as_ref().map_or(ValueRef::Null, |text| ValueRef::Text(text.as_bytes()));
            out.values(tag::SCALE_MAP, 6, |at| if at == 5 { Ok(text) } else { row.get_ref(at) })?;
        }
        Ok(())
    }

    /// The discovered Watermarks whose sources the last scan found, by path,
    /// or the Watermark `only`, whatever is known of its source.
    pub fn browse_watermarks(&self, out: &mut Snapshot<'_>, only: Option<i64>) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(
            "SELECT id, display_name, width, height, created_at, updated_at, source_relative_path, source_present FROM watermarks
             WHERE id = ?1 OR ?1 IS NULL AND source_relative_path IS NOT NULL AND source_present = 1
             ORDER BY source_relative_path COLLATE NOCASE ASC, id ASC",
        )?;
        let mut rows = statement.query([only])?;
        while let Some(row) = rows.next()? {
            out.row(tag::WATERMARK, row)?;
        }
        Ok(())
    }

    /// The default Watermark as it was chosen.
    pub fn browse_default_watermark(&self, out: &mut Snapshot<'_>) -> Result<(), Halt> {
        let stored: Option<String> =
            self.conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [DEFAULT_KEY], |row| row.get(0)).optional()?;
        let id = stored.as_deref().and_then(chosen).map_or(ValueRef::Null, ValueRef::Integer);
        out.values(tag::DEFAULT, 1, |_| Ok(id))
    }
}

#[cfg(test)]
mod tests;
