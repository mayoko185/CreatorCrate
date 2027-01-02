//! What the database knows of the Watermarks: their catalogue, which one is
//! chosen by default, and the scale maps. A Watermark is told as its last scan
//! recorded it, and only a scan (`crate::watermark::scan`) changes what is
//! recorded of one; a default is only a chosen id, whose file the application
//! examines before it offers it.
//!
//! **A discovered Watermark** is known by its path alone. Its name, its id and
//! whatever refers to it stay while its file is changed, missing or back.
//!
//! **The canonical scale map** is the one whose `system_key` is
//! [`CANONICAL_KEY`], which every Watermark run uses. It can be changed but
//! not deleted; no other is used by anything but a preset that refers to it.

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::category::management::{MAX_SAFE_INTEGER, js_trim, utf16_units};
use super::creation::{Decided, Refusal};
use super::logs::Record;
use super::records::Write;
use super::{PersistenceError, Store, now_ms};
use crate::authentication::lower_hex;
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
    /// its discovered source, whether that was present at the last scan, its
    /// storage key, which is no other's ever, and the digest of its content.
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

/// A PNG file a scan found, by its path beneath the Watermark directory.
#[derive(Debug)]
pub struct Found {
    pub path: String,
    pub sha256: [u8; 32],
    pub width: u32,
    pub height: u32,
}

/// What a scan changed: how many Watermarks are new, have another content, are
/// back and are missing now; and how many files there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub added: i64,
    pub updated: i64,
    pub restored: i64,
    pub removed: i64,
    pub total: i64,
}

/// How many Watermarks are marked missing at once.
const MISSING: usize = 64;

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
    /// Records the files a scan `found`, in their order, and that every other
    /// discovered Watermark is missing but those at `retained`, whose files are
    /// there and could not be read.
    pub fn reconcile_watermarks(&self, found: &[Found], retained: &[String]) -> Result<Reconciled, PersistenceError> {
        let at = crate::authentication::service::iso_timestamp(now_ms()).unwrap_or_default();
        let mut done = Reconciled { total: i64::try_from(found.len()).unwrap_or(i64::MAX), ..Reconciled::default() };
        let mut recorded = self
            .conn
            .prepare("SELECT id, source_present, sha256 = ?2 AND width = ?3 AND height = ?4 FROM watermarks WHERE source_relative_path = ?1")?;
        let mut add = self.conn.prepare(
            "INSERT INTO watermarks (display_name, storage_key, sha256, width, height, source_relative_path, source_present, source_last_seen_at)
             VALUES ('source:' || ?1, 'source-' || ?1, ?2, ?3, ?4, ?5, 1, ?6)",
        )?;
        let mut update = self.conn.prepare(
            "UPDATE watermarks SET sha256 = ?2, width = ?3, height = ?4, source_present = 1, source_last_seen_at = ?5, source_missing_at = NULL,
                    updated_at = datetime('now') WHERE id = ?1",
        )?;
        for Found { path, sha256, width, height } in found {
            let sha256 = lower_hex(sha256);
            let record = recorded
                .query_row(params![path, *sha256, width, height], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?, row.get::<_, bool>(2)?)))
                .optional()?;
            let Some((id, present, same)) = record else {
                let name = lower_hex(&Sha256::digest(path.as_bytes())[..16]);
                add.execute(params![*name, *sha256, width, height, path, at])?;
                done.added += 1;
                continue;
            };
            if !present {
                done.restored += 1;
            } else if !same {
                done.updated += 1;
            }
            update.execute(params![id, *sha256, width, height, at])?;
        }
        let mut seen: Vec<&str> = Vec::with_capacity(found.len() + retained.len());
        seen.extend(found.iter().map(|found| found.path.as_str()).chain(retained.iter().map(String::as_str)));
        seen.sort_unstable();
        done.removed = self.mark_missing(&seen, &at)?;
        Ok(done)
    }

    /// Marks every present Watermark missing whose path is none of the sorted
    /// `seen`; how many. What it reads is never what it is changing.
    fn mark_missing(&self, seen: &[&str], at: &str) -> Result<i64, PersistenceError> {
        let mut present = self.conn.prepare(
            "SELECT id, source_relative_path FROM watermarks WHERE source_relative_path IS NOT NULL AND source_present = 1 AND id > ?1 ORDER BY id",
        )?;
        let mut mark = self.conn.prepare(
            "UPDATE watermarks SET source_present = 0, source_missing_at = coalesce(source_missing_at, ?2), updated_at = datetime('now') WHERE id = ?1",
        )?;
        let (mut after, mut removed) = (0, 0);
        loop {
            let (mut ids, mut count) = ([0; MISSING], 0);
            let mut rows = present.query([after])?;
            while count < MISSING
                && let Some(row) = rows.next()?
            {
                after = row.get(0)?;
                if seen.binary_search(&row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?).is_err() {
                    ids[count] = after;
                    count += 1;
                }
            }
            drop(rows);
            for id in &ids[..count] {
                mark.execute(params![id, at])?;
                removed += 1;
            }
            if count < MISSING {
                return Ok(removed);
            }
        }
    }

    /// Logs what came of the first scan of this database: what it `came` to
    /// with how many files that could not be read, or why it failed. A log that
    /// cannot be written changes nothing of it.
    pub fn log_initial_watermark_scan(&self, came: Result<(&Reconciled, u64), &str>) {
        let (level, event, message, context) = match came {
            Ok((Reconciled { added, updated, restored, removed, total }, failed)) => (
                if failed > 0 { "warn" } else { "info" },
                "runtime.watermark.initial_scan.completed",
                "Initial global Watermark scan completed.",
                json!({ "total": total, "added": added, "updated": updated, "restored": restored, "removed": removed, "failed": failed }),
            ),
            Err(code) => ("error", "runtime.watermark.initial_scan.failed", "Initial global Watermark scan failed.", json!({ "code": code })),
        };
        let _ = self.append_log(&Record {
            occurred_at_ms: now_ms(),
            level,
            kind: "diagnostic",
            subsystem: "runtime".to_owned(),
            event: event.to_owned(),
            message: message.to_owned(),
            project: None,
            correlation: None,
            context: context.to_string(),
        });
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
            "SELECT id, display_name, width, height, created_at, updated_at, source_relative_path, source_present, storage_key, sha256 FROM watermarks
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
