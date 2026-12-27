//! The processing presets: the catalogue of each processing type, the import
//! of a bundle and the system presets every installation begins with. What a
//! preset may hold is `crate::presets`'s to say; what is decided here is
//! decided and written in the caller's one transaction, in the application's
//! own order of checks and with its codes and messages.
//!
//! **Names** are unique within a processing type but for case, which the
//! table's own index decides, for the system presets as for any other.
//!
//! **Import.** A bundle is checked in full before anything is written. A name
//! that is taken, by a preset or by an earlier one of the bundle, is followed
//! by the first free ` (n)`. The batch records how many presets were imported
//! and renamed, and which they are, in the bundle's order: a preset deleted
//! later leaves its batch with it, and another that reuses its id or name is
//! never one of them.
//!
//! **System presets** ([`establish_reference`]) are established once for each
//! version of them, which a key of `app_meta` marks in the same transaction. A
//! preset still identified by its `system_key` takes the version's settings
//! and keeps its id and name; a missing one is created. After that they are
//! the user's: one renamed, changed or deleted stays so.
//!
//! **Stored settings** are told as they are normalized now, and a preset whose
//! stored settings cannot be is told as invalid, never repaired.

mod reference;

use std::collections::HashMap;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::creation::{Claims, Decided, Refusal};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::presets::{self, Order, Type, text};
use crate::reads::snapshot::{Halt, Snapshot};

pub const NOT_FOUND: &str = "PRESET_NOT_FOUND";
/// The stored settings are none this release understands.
pub const STORED_INVALID: &str = "PRESET_INVALID";
const NAME_CONFLICT: &str = "PRESET_NAME_CONFLICT";
const NAME_CONFLICT_MESSAGE: &str = "A preset with that operation type and display name already exists.";
/// The refusals of a keyed creation, which its receipt keeps.
pub const NAME_TAKEN: &str = "PRESET_NAME_TAKEN";
pub const INVALID: &str = "PRESET_INVALID";
pub const BUNDLE_INVALID: &str = "PRESET_BUNDLE_INVALID";

/// The one version of stored settings.
const CONFIG_VERSION: i64 = 1;
/// The largest stored settings read. A request that could store any is far
/// smaller.
pub(super) const CONFIG_BYTES: usize = 512 * 1024;
/// What a decision about a preset or a scale map holds at most of the stored
/// text it reads, beside its request: the text and its normalized form.
pub const WORKING_BYTES: u64 = 4 * CONFIG_BYTES as u64;
/// How often another name is tried for a system preset.
const REFERENCE_NAMES: usize = 100;

/// The records of the preset reads, after the settings reads' own.
pub mod tag {
    /// A preset: id, processing type, name, system key, version of its
    /// settings, created, updated, and its settings as JSON text, or null for
    /// one whose stored settings are invalid.
    pub const PRESET: u8 = 60;
    /// What a keyed creation made: its operation, and for an import its
    /// processing type and how many presets it imported and renamed. The
    /// presets that still exist follow.
    pub const CREATED: u8 = 61;
}

/// A preset as a decision reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetRow {
    pub id: i64,
    pub kind: Type,
    pub display_name: String,
}

/// A `processing_preset_import_batches` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportBatch {
    pub id: i64,
    pub kind: Type,
    pub imported: i64,
    pub renamed: i64,
}

fn kind_at(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Type> {
    let name = row.get_ref(column)?.as_str()?;
    Type::parse(name).ok_or_else(|| rusqlite::Error::UserFunctionError(format!("unknown processing type {name:?}").into()))
}

/// The preset `id` that `operation_id` created, while it exists.
pub(super) fn created_preset(conn: &Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<PresetRow>> {
    conn.query_row(
        "SELECT p.id, p.operation_type, p.display_name FROM processing_presets p
         JOIN processing_preset_creation_operations o ON o.preset_id = p.id
         WHERE p.id = ?1 AND o.operation_id = ?2",
        params![id, operation_id],
        |row| Ok(PresetRow { id: row.get(0)?, kind: kind_at(row, 1)?, display_name: row.get(2)? }),
    )
    .optional()
}

/// The batch `id` that `operation_id` imported.
pub(super) fn imported_batch(conn: &Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<ImportBatch>> {
    conn.query_row(
        "SELECT id, operation_type, imported_count, renamed_count FROM processing_preset_import_batches
         WHERE id = ?1 AND operation_id = ?2",
        params![id, operation_id],
        |row| Ok(ImportBatch { id: row.get(0)?, kind: kind_at(row, 1)?, imported: row.get(2)?, renamed: row.get(3)? }),
    )
    .optional()
}

/// Whether a write was refused because its name is taken.
fn name_taken(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, Some(message))
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE && message.contains("display_name")
    )
}

/// Stored settings as they are normalized now, or `None` if they are none.
fn stored_config(kind: Type, version: i64, stored: &str, order: Order) -> Option<String> {
    if version != CONFIG_VERSION || stored.len() > CONFIG_BYTES {
        return None;
    }
    presets::config(kind, Some(text::accepts(stored)?)).ok().map(|config| config.text(order))
}

/// Submitted settings as they are stored.
fn submitted_config(kind: Type, submitted: &str) -> Result<String, presets::Problem> {
    let unreadable = || presets::Problem { code: presets::INVALID_CONFIG, message: "Preset configuration is invalid.".to_owned() };
    let node = text::accepts(submitted).ok_or_else(unreadable)?;
    presets::config(kind, Some(node)).map(|config| config.text(Order::Sorted))
}

const INSERT: &str = "INSERT INTO processing_presets (operation_type, display_name, system_key, config_version, config_json)
    VALUES (?1, ?2, ?3, ?4, ?5)";

impl Write<'_> {
    /// Adds a preset of the submitted name and settings, for a keyed creation.
    pub fn add_preset(&self, kind: Type, name: &str, config: &str) -> Result<Decided<PresetRow>, PersistenceError> {
        let display_name = match presets::name(name) {
            Ok(name) => name,
            Err(problem) => return Ok(Err(Refusal::field(INVALID, "displayName", problem.message))),
        };
        let config = match submitted_config(kind, config) {
            Ok(config) => config,
            Err(problem) => return Ok(Err(Refusal::field(INVALID, "config", problem.message))),
        };
        match self.conn.execute(INSERT, params![kind.name(), display_name, None::<&str>, CONFIG_VERSION, config]) {
            Ok(_) => Ok(Ok(PresetRow { id: self.conn.last_insert_rowid(), kind, display_name: display_name.to_owned() })),
            Err(error) if name_taken(&error) => Ok(Err(Refusal::field(NAME_TAKEN, "displayName", NAME_CONFLICT_MESSAGE))),
            Err(error) => Err(error.into()),
        }
    }

    /// Records the preset `id` as what the operation of `claims` created.
    pub fn record_created_preset(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO processing_preset_creation_operations (preset_id, operation_id) VALUES (?1, ?2)",
            params![id, claims.operation_id()],
        )?;
        Ok(())
    }

    /// Imports the bundle `submitted` as the batch of the operation of
    /// `claims` (see the module documentation).
    pub fn import_presets(&self, kind: Type, submitted: &str, claims: &Claims) -> Result<Decided<ImportBatch>, PersistenceError> {
        let refused = |message: String| Ok(Err(Refusal::field(BUNDLE_INVALID, "presets", message)));
        let Some(node) = text::accepts(submitted) else { return refused("The preset bundle is not valid JSON.".to_owned()) };
        let bundle = match presets::bundle(node) {
            Ok(bundle) => bundle,
            Err(problem) => return refused(problem.message),
        };
        if bundle.kind != kind {
            return refused("The preset bundle belongs to a different processing type.".to_owned());
        }
        let mut insert = self.conn.prepare(INSERT)?;
        let mut ids: Vec<i64> = Vec::new();
        let mut renamed = 0;
        // The first ` (n)` not yet known to be taken, by name but for case:
        // what this transaction found taken stays taken in it.
        let mut free: HashMap<String, u32> = HashMap::new();
        for preset in bundle.presets() {
            self.check_interrupted()?;
            let (name, config) = match preset {
                Ok(preset) => preset,
                Err(problem) => return refused(problem.message),
            };
            let config = config.text(Order::Sorted);
            let next = free.entry(name.to_ascii_lowercase()).or_insert(0);
            loop {
                let candidate = if *next == 0 { name.clone() } else { format!("{name} ({next})") };
                let suffixed = *next > 0;
                *next += 1;
                match insert.execute(params![kind.name(), candidate, None::<&str>, CONFIG_VERSION, config]) {
                    Ok(_) => {
                        renamed += i64::from(suffixed);
                        break;
                    }
                    Err(error) if name_taken(&error) => self.check_interrupted()?,
                    Err(error) => return Err(error.into()),
                }
            }
            ids.push(self.conn.last_insert_rowid());
        }
        let imported = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        let id = self.conn.query_row(
            "INSERT INTO processing_preset_import_batches (operation_id, operation_type, imported_count, renamed_count)
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
            params![claims.operation_id(), kind.name(), imported, renamed],
            |row| row.get(0),
        )?;
        let mut member =
            self.conn.prepare("INSERT INTO processing_preset_import_batch_presets (batch_id, position, preset_id) VALUES (?1, ?2, ?3)")?;
        for (position, preset) in ids.iter().enumerate() {
            self.check_interrupted()?;
            member.execute(params![id, i64::try_from(position).unwrap_or(i64::MAX), preset])?;
        }
        Ok(Ok(ImportBatch { id, kind, imported, renamed }))
    }

    /// The preset `id` with its stored settings, sorted; refused while it
    /// does not exist or they are invalid.
    fn usable_preset(&self, id: i64) -> Result<Decided<(PresetRow, Option<String>)>, PersistenceError> {
        let found = self
            .conn
            .query_row(
                "SELECT id, operation_type, display_name, config_version, config_json FROM processing_presets WHERE id = ?1",
                [id],
                |row| {
                    let preset = PresetRow { id: row.get(0)?, kind: kind_at(row, 1)?, display_name: row.get(2)? };
                    let config = stored_config(preset.kind, row.get(3)?, row.get_ref(4)?.as_str()?, Order::Sorted);
                    Ok((preset, config))
                },
            )
            .optional()?;
        Ok(found.ok_or_else(|| Refusal::field(NOT_FOUND, "id", "Processing preset not found.")))
    }

    /// Gives the preset `id` another name; whether it had another before.
    pub fn rename_preset(&self, id: i64, name: &str) -> Result<Decided<(PresetRow, bool)>, PersistenceError> {
        let (mut preset, config) = match self.usable_preset(id)? {
            Ok(found) => found,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let name = match presets::name(name) {
            Ok(name) => name,
            Err(problem) => return Ok(Err(Refusal::field(problem.code, "displayName", problem.message))),
        };
        if config.is_none() {
            return Ok(Err(stored_invalid()));
        }
        if preset.display_name == name {
            return Ok(Ok((preset, false)));
        }
        let written = self
            .conn
            .execute("UPDATE processing_presets SET display_name = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, name]);
        match written {
            Ok(_) => {
                name.clone_into(&mut preset.display_name);
                Ok(Ok((preset, true)))
            }
            Err(error) if name_taken(&error) => Ok(Err(Refusal::field(NAME_CONFLICT, "displayName", NAME_CONFLICT_MESSAGE))),
            Err(error) => Err(error.into()),
        }
    }

    /// Gives the preset `id` the submitted settings; whether they mean
    /// anything else than those it had.
    pub fn replace_preset(&self, id: i64, submitted: &str) -> Result<Decided<(PresetRow, bool)>, PersistenceError> {
        let (preset, stored) = match self.usable_preset(id)? {
            Ok(found) => found,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let config = match submitted_config(preset.kind, submitted) {
            Ok(config) => config,
            Err(problem) => return Ok(Err(Refusal::field(problem.code, "config", problem.message))),
        };
        let Some(stored) = stored else { return Ok(Err(stored_invalid())) };
        if stored == config {
            return Ok(Ok((preset, false)));
        }
        self.conn.execute(
            "UPDATE processing_presets SET config_json = ?2, watermark_id = NULL, scale_map_id = NULL, updated_at = datetime('now')
             WHERE id = ?1",
            params![id, config],
        )?;
        Ok(Ok((preset, true)))
    }

    /// Deletes the preset `id`, whatever its stored settings are.
    pub fn delete_preset(&self, id: i64) -> Result<Decided<PresetRow>, PersistenceError> {
        let deleted = self
            .conn
            .query_row("DELETE FROM processing_presets WHERE id = ?1 RETURNING id, operation_type, display_name", [id], |row| {
                Ok(PresetRow { id: row.get(0)?, kind: kind_at(row, 1)?, display_name: row.get(2)? })
            })
            .optional()?;
        Ok(deleted.ok_or_else(|| Refusal::field(NOT_FOUND, "id", "Processing preset not found.")))
    }
}

fn stored_invalid() -> Refusal {
    Refusal::field(STORED_INVALID, "config", "Stored preset configuration is invalid.")
}

const COLUMNS: &str = "p.id, p.operation_type, p.display_name, p.system_key, p.config_version, p.created_at, p.updated_at, p.config_json";

impl Store {
    fn write_presets(&self, out: &mut Snapshot<'_>, from: &str, values: impl rusqlite::Params) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(&format!("SELECT {COLUMNS} FROM processing_presets p {from}"))?;
        let mut rows = statement.query(values)?;
        while let Some(row) = rows.next()? {
            let config = stored_config(kind_at(row, 1)?, row.get(4)?, row.get_ref(7)?.as_str().map_err(rusqlite::Error::from)?, Order::Listed);
            let config = config.as_ref().map_or(ValueRef::Null, |config| ValueRef::Text(config.as_bytes()));
            out.values(tag::PRESET, 8, |at| if at == 7 { Ok(config) } else { row.get_ref(at) })?;
        }
        Ok(())
    }

    /// Every preset, or those of one processing type, by type and name.
    pub fn browse_presets(&self, out: &mut Snapshot<'_>, kind: Option<Type>) -> Result<(), Halt> {
        self.write_presets(
            out,
            "WHERE ?1 IS NULL OR p.operation_type = ?1 ORDER BY p.operation_type ASC, p.display_name COLLATE NOCASE ASC, p.id ASC",
            [kind.map(Type::name)],
        )
    }

    pub fn browse_preset(&self, out: &mut Snapshot<'_>, id: i64) -> Result<(), Halt> {
        self.write_presets(out, "WHERE p.id = ?1", [id])
    }

    /// What each of `operations` made, a preset or a batch, with the presets
    /// of it that still exist; nothing for one that made neither.
    pub fn browse_created_presets(&self, out: &mut Snapshot<'_>, operations: &[String]) -> Result<(), Halt> {
        for operation in operations {
            let batch: Option<(i64, String, i64, i64)> = self
                .conn
                .prepare("SELECT id, operation_type, imported_count, renamed_count FROM processing_preset_import_batches WHERE operation_id = ?1")?
                .query_row([operation], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                .optional()?;
            let mut created = self.conn.prepare("SELECT ?1, ?2, ?3, ?4")?;
            let (kind, imported, renamed) = batch.as_ref().map_or((None, None, None), |(_, kind, imported, renamed)| {
                (Some(kind.as_str()), Some(imported), Some(renamed))
            });
            let mut rows = created.query(params![operation, kind, imported, renamed])?;
            while let Some(row) = rows.next()? {
                out.row(tag::CREATED, row)?;
            }
            match batch {
                Some((id, ..)) => self.write_presets(
                    out,
                    "JOIN processing_preset_import_batch_presets m ON m.preset_id = p.id WHERE m.batch_id = ?1 ORDER BY m.position",
                    [id],
                )?,
                None => self.write_presets(
                    out,
                    "JOIN processing_preset_creation_operations o ON o.preset_id = p.id WHERE o.operation_id = ?1",
                    [operation],
                )?,
            }
        }
        Ok(())
    }
}

/// Establishes the system presets and the reference scale map in the database
/// of `generation`, unless this version of them was before; whether it did.
pub fn establish_reference(conn: &mut Connection, generation: &str) -> Result<bool, PersistenceError> {
    use reference::{MARKER, PRESETS, SCALE_MAP, SCALE_MAP_KEY, SCALE_MAP_NAME};
    let established = |conn: &Connection| -> rusqlite::Result<bool> {
        Ok(conn.query_row("SELECT 1 FROM app_meta WHERE key = ?1", [MARKER], |_| Ok(())).optional()?.is_some())
    };
    if established(conn)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::check_generation(&tx, generation)?;
    if established(&tx)? {
        return Ok(false);
    }
    // Under its own name, or the first free one that tells whose it is.
    let named = |name: &str, insert: &dyn Fn(&str) -> rusqlite::Result<usize>| -> Result<(), PersistenceError> {
        for attempt in 0..REFERENCE_NAMES {
            let written = match attempt {
                0 => insert(name),
                1 => insert(&format!("{name} (CreatorCrate)")),
                more => insert(&format!("{name} (CreatorCrate {more})")),
            };
            match written {
                Ok(_) => return Ok(()),
                Err(error) if name_taken(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(PersistenceError::Conflict(format!("no name is free for {name:?}")))
    };
    let known = |table: &str, key: &str| -> rusqlite::Result<bool> {
        let found = tx.query_row(&format!("SELECT 1 FROM {table} WHERE system_key = ?1"), [key], |_| Ok(()));
        Ok(found.optional()?.is_some())
    };
    if !known("watermark_scale_maps", SCALE_MAP_KEY)? {
        named(SCALE_MAP_NAME, &|name| {
            tx.execute(
                "INSERT INTO watermark_scale_maps (display_name, system_key, definition_json) VALUES (?1, ?2, ?3)",
                params![name, SCALE_MAP_KEY, SCALE_MAP],
            )
        })?;
    }
    for preset in &PRESETS {
        if known("processing_presets", preset.system_key)? {
            tx.execute(
                "UPDATE processing_presets
                 SET config_version = ?2, config_json = ?3, watermark_id = NULL, scale_map_id = NULL, updated_at = datetime('now')
                 WHERE system_key = ?1",
                params![preset.system_key, CONFIG_VERSION, preset.config],
            )?;
            continue;
        }
        named(preset.display_name, &|name| {
            tx.execute(INSERT, params![preset.kind.name(), name, preset.system_key, CONFIG_VERSION, preset.config])
        })?;
    }
    tx.execute("INSERT INTO app_meta (key, value) VALUES (?1, '1')", [MARKER])?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
pub(crate) mod tests;
