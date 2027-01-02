//! What the database holds of a change of where an asset's file is
//! ([`crate::assets`]): the decision about it, the record of what is under way
//! and the asset's row.
//!
//! **Decided, admitted, registered.** A change is decided from the records
//! alone ([`Store::plan_asset_change`]), before storage is asked for anything.
//! It is admitted ([`Write::admit_asset_changes`]) and registered
//! ([`Write::register_asset_changes`]) in one short transaction each, and each
//! decides again whether what the change was decided from still holds
//! ([`holds`]). No transaction spans storage.
//!
//! **The record of what is under way** is an ordinary native operation in the
//! scope of the project's directory, under a label of its own ([`LABEL`]), with
//! one `move` item for each file. An item is pending from its admission on, so
//! that a scan, a processing writer or another change leaves both its names
//! alone (`super::holds`, `super::scan`). Its context keeps what its file is
//! recognized by and everything its registration depends on, so an interrupted
//! one is resolved from its record.
//!
//! **What is refused.** No change is admitted while a native item is pending,
//! or evidence of an outgoing processing writer is not dispensable, at either
//! of its names, above or beneath them, names compared folded.
//!
//! **Registration** commits the asset's new location, the round's receipt and
//! the activity together, and ends the protection. The asset keeps its id, so
//! whatever refers to it (releases, primary images, tags, notes) stays.
//!
//! What is done with the files of several assets at once is [`batch`]'s, and
//! what the review of an Auto Rename depends on is [`numbering`]'s.

pub mod batch;
pub mod numbering;

use base64::Engine as _;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::category::plain_component;
use super::creation::{Decided, Refusal};
use super::logs::Record;
use super::obligations::read_standing;
use super::projects::{COMPENSATED, COMPLETED, KEPT};
use super::records::{Effect, ItemOutcome, ItemState, OperationFields, OperationId, Origin, Phase, PlannedItem, Write};
use super::{PersistenceError, Store, now_ms};
use crate::authentication::service::iso_timestamp;
use crate::durable::{Names, private_dir};
use crate::jobs::authority::{Relation, relation};
use crate::scan::walk::{extension, media_type, name_of};

/// The operation label of a change of an asset's file.
pub const LABEL: &str = "Asset change";
/// The member of an item's context that names one.
const CONTEXT: &str = "asset_change";
const VERSION: u64 = 1;
/// The longest path a change is made of: Linux takes none that is longer.
pub const PATH_BYTES: usize = 4096;
/// The longest name of one entry.
pub const NAME_BYTES: usize = 255;
/// The name of the ownership marker, which no asset takes.
const MARKER: &str = ".creatorcrate-owner";
const REVIEW_DOMAIN: &str = "creatorcrate.asset-delete-review.v1";

pub const PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
pub const PROJECT_ARCHIVED: &str = "PROJECT_ARCHIVED";
pub const ASSET_NOT_FOUND: &str = "ASSET_NOT_FOUND";
pub const ASSET_MISSING: &str = "ASSET_MISSING";
pub const REVIEW_STALE: &str = "ASSET_REVIEW_STALE";
pub const INVALID_FILENAME: &str = "INVALID_FILENAME";
pub const UNCHANGED: &str = "UNCHANGED_LOCATION";
pub const CASE_ONLY: &str = "CASE_ONLY_RENAME_UNSUPPORTED";
pub const CATEGORY_INVALID: &str = "DESTINATION_CATEGORY_INVALID";
pub const CATEGORY_DISABLED: &str = "DESTINATION_CATEGORY_DISABLED";
pub const DIRECTORY_UNSAFE: &str = "DESTINATION_DIRECTORY_UNSAFE";
pub const SOURCE_UNSAFE: &str = "SOURCE_PATH_UNSAFE";
pub const CONFLICT: &str = "DESTINATION_CONFLICT";
pub const PATH_PENDING: &str = "NATIVE_PATH_PENDING";
/// What the change was decided from is no longer so, for no reason of its own.
pub const BUSY: &str = "PROJECT_BUSY";

/// Where the file of an asset is to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Beside where it is, under this name.
    Name(String),
    /// Likewise, under this name with the extension it has.
    Basename(String),
    /// Directly in the directory of this category, or of the project.
    Into(Option<i64>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub project: i64,
    pub asset: i64,
    pub change: Change,
    /// The witness of the state of the asset the change was asked for
    /// (`src/services/asset-delete-review.js`).
    pub reviewed: Option<String>,
}

/// The category a file is moved into, by its id and its directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Category {
    pub id: i64,
    pub slug: String,
}

/// What a change does to the asset's place among the categories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Nothing: only its name changes.
    Kept,
    /// Directly into a category, or into none.
    Into(Option<Category>),
}

/// A change that is decided, with everything it was decided from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moving {
    pub project: i64,
    /// The project's directory, and the token of its established ownership.
    pub directory: String,
    pub owner: String,
    pub asset: i64,
    pub from: String,
    pub to: String,
    pub place: Place,
    /// The category the asset is in.
    pub was: Option<i64>,
    /// The source it had, where that was reviewed.
    pub generation: Option<i64>,
}

/// What was decided of a change, in the order it is told: each refusal comes
/// only after what storage has to say before it.
#[derive(Debug, PartialEq, Eq)]
pub enum Planned {
    /// The project has no directory, or none established as its own.
    Unowned { directory: bool },
    /// Refused, once the project's directory is proven its own.
    Refused { directory: String, owner: String, code: &'static str },
    Moving {
        moving: Moving,
        /// Refused, once the category's directory was found.
        code: Option<&'static str>,
        /// An asset is recorded there: refused once the file was found.
        taken: bool,
    },
}

/// What a file is recognized by. A share may give a file another number once it
/// is mounted again, so its size and time tell it as well.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub device: u64,
    /// 0 where the storage reports none.
    pub file: u64,
    pub size: i64,
    /// In nanoseconds, and as the application records it.
    pub modified_ns: i128,
    pub modified_ms: i64,
}

impl Facts {
    /// Whether the storage gives both one number.
    pub fn numbered_as(&self, other: &Facts) -> bool {
        self.file > 0 && (self.device, self.file) == (other.device, other.file)
    }

    pub fn same_file(&self, other: &Facts) -> bool {
        self.numbered_as(other) || (self.size, self.modified_ns) == (other.size, other.modified_ns)
    }

    /// As a record keeps them.
    fn recorded(&self) -> Value {
        json!([self.device.to_string(), self.file.to_string(), self.size.to_string(), self.modified_ns.to_string(), self.modified_ms.to_string()])
    }

    fn from_record(recorded: &Value) -> Option<Facts> {
        let [device, file, size, modified_ns, modified_ms] = recorded.as_array()?.as_slice() else { return None };
        Some(Facts {
            device: device.as_str()?.parse().ok()?,
            file: file.as_str()?.parse().ok()?,
            size: size.as_str()?.parse().ok()?,
            modified_ns: modified_ns.as_str()?.parse().ok()?,
            modified_ms: modified_ms.as_str()?.parse().ok()?,
        })
    }
}

struct Asset {
    project: i64,
    category: Option<i64>,
    path: String,
    filename: String,
    generation: i64,
    present: bool,
}

/// Why `name` is not one a file can have on every storage the application
/// supports (`src/services/asset-filename-validation.js`).
pub fn unusable(name: &str) -> bool {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let base = name.split('.').next().unwrap_or_default().to_uppercase();
    let numbered = |prefix: &str| base.strip_prefix(prefix).is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']));
    name.is_empty()
        || name.chars().any(|c| c < ' ' || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        || name.ends_with(['.', ' '])
        || RESERVED.contains(&base.as_str())
        || numbered("COM")
        || numbered("LPT")
        || name.len() > NAME_BYTES
}

/// The name with `basename` and the extension of `current`, as it is written.
pub fn with_extension(basename: &str, current: &str) -> String {
    match current.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < current.len() => format!("{basename}{}", &current[dot..]),
        _ => basename.to_owned(),
    }
}

/// The witness of an asset's state, as the application derives it.
fn review(id: i64, asset: &Asset) -> String {
    let category = asset.category.map(|id| id.to_string()).unwrap_or_default();
    let parts = [REVIEW_DOMAIN, &asset.project.to_string(), &id.to_string(), &category, &asset.path, &asset.generation.to_string()];
    let mut hasher = Sha256::new();
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            hasher.update([0]);
        }
        hasher.update(part.as_bytes());
    }
    format!("v1.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize()))
}

/// The asset `id` of `project`; another project's is none.
fn asset(conn: &Connection, project: i64, id: i64) -> Result<Option<Asset>, PersistenceError> {
    let found = conn
        .query_row(
            "SELECT category_id, CASE WHEN octet_length(relative_path) <= ?3 THEN relative_path ELSE '' END,
                    CASE WHEN octet_length(filename) <= ?3 THEN filename ELSE '' END, source_generation, is_present = 1
             FROM assets WHERE id = ?1 AND project_id = ?2",
            params![id, project, PATH_BYTES as i64],
            |row| {
                Ok(Asset { project, category: row.get(0)?, path: row.get(1)?, filename: row.get(2)?, generation: row.get(3)?, present: row.get(4)? })
            },
        )
        .optional()?;
    if found.as_ref().is_some_and(|asset| asset.path.is_empty() || asset.filename.is_empty()) {
        return Err(PersistenceError::Conflict("the asset is recorded under a path no file can have".to_owned()));
    }
    Ok(found)
}

fn taken(conn: &Connection, project: i64, path: &str) -> rusqlite::Result<bool> {
    conn.prepare("SELECT 1 FROM assets WHERE project_id = ?1 AND relative_path = ?2")?.exists(params![project, path])
}

/// The directory of category `id` of `project`, and whether it is enabled.
fn category(conn: &Connection, project: i64, id: i64) -> rusqlite::Result<Option<(String, bool)>> {
    conn.query_row(
        "SELECT directory_slug, enabled = 1 FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
        [project, id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn plan(conn: &Connection, asked: &Asked) -> Result<Decided<Planned>, PersistenceError> {
    let refuse = |code| Ok(Err(Refusal::code(code)));
    let present = |found: Option<Asset>| match found {
        None => Err(ASSET_NOT_FOUND),
        Some(asset) if !asset.present => Err(ASSET_MISSING),
        Some(asset) => Ok(asset),
    };
    // A basename is completed from the asset, so its asset comes first.
    let mut early = None;
    match &asked.change {
        Change::Name(name) if unusable(name) => return refuse(INVALID_FILENAME),
        Change::Basename(basename) => match present(asset(conn, asked.project, asked.asset)?) {
            Err(code) => return refuse(code),
            Ok(found) if unusable(basename) || unusable(&with_extension(basename, name_of(&found.path))) => return refuse(INVALID_FILENAME),
            Ok(found) => early = Some(found),
        },
        Change::Name(_) | Change::Into(_) => {}
    }
    let Some(standing) = read_standing(conn, asked.project)? else { return refuse(PROJECT_NOT_FOUND) };
    if standing.archived {
        return refuse(PROJECT_ARCHIVED);
    }
    let asset = match early {
        Some(asset) => asset,
        None => match present(asset(conn, asked.project, asked.asset)?) {
            Err(code) => return refuse(code),
            Ok(asset) => asset,
        },
    };
    if asked.reviewed.as_ref().is_some_and(|reviewed| *reviewed != review(asked.asset, &asset)) {
        return refuse(REVIEW_STALE);
    }
    let reserved = |path: &str| path.to_lowercase() == MARKER;
    let renamed = match &asked.change {
        Change::Into(_) => None,
        Change::Name(name) => Some(name.clone()),
        Change::Basename(basename) => Some(with_extension(basename, name_of(&asset.path))),
    };
    let mut to = String::new();
    if let Some(name) = &renamed {
        let current = name_of(&asset.path);
        if name == current {
            return refuse(UNCHANGED);
        }
        if name.to_lowercase() == current.to_lowercase() {
            return refuse(CASE_ONLY);
        }
        to = format!("{}{name}", &asset.path[..asset.path.len() - current.len()]);
        if reserved(&to) {
            return refuse(INVALID_FILENAME);
        }
    }
    let Some(directory) = standing.directory else { return Ok(Ok(Planned::Unowned { directory: false })) };
    let Some(owner) = standing.owner else { return Ok(Ok(Planned::Unowned { directory: true })) };
    let mut code = None;
    let place = match asked.change {
        Change::Name(_) | Change::Basename(_) => Place::Kept,
        Change::Into(into) => {
            let into = match into {
                None => None,
                Some(id) => match category(conn, asked.project, id)? {
                    None => return Ok(Ok(Planned::Refused { directory, owner, code: CATEGORY_INVALID })),
                    Some((_, false)) => return Ok(Ok(Planned::Refused { directory, owner, code: CATEGORY_DISABLED })),
                    Some((slug, true)) if !plain_component(&slug) => return Ok(Ok(Planned::Refused { directory, owner, code: DIRECTORY_UNSAFE })),
                    Some((slug, true)) => Some(Category { id, slug }),
                },
            };
            to = into.as_ref().map_or_else(|| asset.filename.clone(), |into| format!("{}/{}", into.slug, asset.filename));
            code = if to == asset.path {
                Some(UNCHANGED)
            } else {
                reserved(&to).then_some(INVALID_FILENAME)
            };
            Place::Into(into)
        }
    };
    if to.len() > PATH_BYTES {
        return Ok(Ok(Planned::Refused { directory, owner, code: DIRECTORY_UNSAFE }));
    }
    let moving = Moving {
        project: asked.project,
        directory,
        owner,
        asset: asked.asset,
        from: asset.path,
        to,
        place,
        was: asset.category,
        generation: asked.reviewed.is_some().then_some(asset.generation),
    };
    let taken = taken(conn, asked.project, &moving.to)?;
    Ok(Ok(Planned::Moving { moving, code, taken }))
}

/// Whether everything `moving` was decided from is still so, and if not, why
/// the change is refused now.
fn holds(conn: &Connection, moving: &Moving) -> Result<Decided<()>, PersistenceError> {
    let refuse = |code| Ok(Err(Refusal::code(code)));
    let Some(standing) = read_standing(conn, moving.project)? else { return refuse(PROJECT_NOT_FOUND) };
    if standing.archived {
        return refuse(PROJECT_ARCHIVED);
    }
    if standing.directory.as_ref() != Some(&moving.directory) || standing.owner.as_ref() != Some(&moving.owner) {
        return refuse(BUSY);
    }
    let Some(asset) = asset(conn, moving.project, moving.asset)? else { return refuse(ASSET_NOT_FOUND) };
    if !asset.present {
        return refuse(ASSET_MISSING);
    }
    if asset.path != moving.from || asset.category != moving.was || moving.generation.is_some_and(|reviewed| reviewed != asset.generation) {
        return refuse(if moving.generation.is_some() { REVIEW_STALE } else { BUSY });
    }
    if let Place::Into(Some(into)) = &moving.place {
        match category(conn, moving.project, into.id)? {
            None => return refuse(CATEGORY_INVALID),
            Some((_, false)) => return refuse(CATEGORY_DISABLED),
            Some((slug, true)) if slug != into.slug => return refuse(BUSY),
            Some(_) => {}
        }
    }
    if taken(conn, moving.project, &moving.to)? {
        return refuse(CONFLICT);
    }
    Ok(Ok(()))
}

/// What an item's record keeps of its change. A change that is resolved from
/// its record was reviewed when it was admitted.
fn context(moving: &Moving, facts: &Facts) -> String {
    let into = match &moving.place {
        Place::Kept => Value::Null,
        Place::Into(None) => json!({}),
        Place::Into(Some(into)) => json!({ "category": into.id, "slug": into.slug }),
    };
    json!({ CONTEXT: {
        "version": VERSION, "asset": moving.asset, "was": moving.was, "into": into,
        "directory": moving.directory, "owner": moving.owner,
        "file": facts.recorded(),
    } })
    .to_string()
}

fn recorded(project: i64, from: String, to: String, context: &str) -> Option<(Moving, Facts)> {
    let context: Value = serde_json::from_str(context).ok()?;
    let context = context.get(CONTEXT)?;
    if context.get("version")?.as_u64()? != VERSION {
        return None;
    }
    let text = |name: &str| context.get(name)?.as_str().map(str::to_owned);
    let place = match context.get("into")? {
        Value::Null => Place::Kept,
        Value::Object(into) if into.is_empty() => Place::Into(None),
        into => Place::Into(Some(Category { id: into.get("category")?.as_i64()?, slug: into.get("slug")?.as_str()?.to_owned() })),
    };
    let was = match context.get("was")? {
        Value::Null => None,
        was => Some(was.as_i64()?),
    };
    let facts = Facts::from_record(context.get("file")?)?;
    let moving = Moving {
        project,
        directory: text("directory")?,
        owner: text("owner")?,
        asset: context.get("asset")?.as_i64()?,
        from,
        to,
        place,
        was,
        generation: None,
    };
    Some((moving, facts))
}

/// The columns of an asset's row that are told once it is registered.
const TOLD: &str = "id, project_id, category_id, relative_path, nested_path, filename, extension, mime_type, size_bytes, modified_at,
    source_animated, source_generation, is_present, last_seen_at, missing_since, created_at, updated_at";
/// A path takes six bytes for one where all of it has to be escaped, and an
/// asset has its path and the part of it beneath its category.
const _: () = assert!(6 * (2 * PATH_BYTES + 2 * NAME_BYTES) + 8 * 1024 <= crate::protocol::MAX_MESSAGE_BYTES);

/// Records where the file of asset `?2` of project `?1` is now, which was at
/// `?3`: its place among the categories stays if `?8`, and is `?9` otherwise.
const RELOCATE: &str = "UPDATE assets SET relative_path = ?4, filename = ?5, extension = ?6, mime_type = ?7,
         category_id = CASE WHEN ?8 THEN category_id ELSE ?9 END, nested_path = CASE WHEN ?8 THEN nested_path ELSE '' END,
         size_bytes = ?10, modified_at = ?11, is_present = 1, last_seen_at = datetime('now'), missing_since = NULL,
         updated_at = datetime('now')
     WHERE project_id = ?1 AND id = ?2 AND relative_path = ?3";

fn told(row: &Row<'_>) -> rusqlite::Result<Value> {
    let mut told = Map::new();
    for (index, name) in row.as_ref().column_names().into_iter().enumerate() {
        let value = match row.get_ref(index)? {
            ValueRef::Integer(value) => value.into(),
            ValueRef::Text(_) => row.get::<_, String>(index)?.into(),
            ValueRef::Real(value) => value.into(),
            ValueRef::Null | ValueRef::Blob(_) => Value::Null,
        };
        told.insert(name.to_owned(), value);
    }
    Ok(Value::Object(told))
}

fn outcome(state: ItemState, pending: bool, detail: Option<&str>) -> ItemOutcome {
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

/// An operation that was recorded and has not ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Interrupted {
    /// It has: nothing is left to do.
    Settled,
    /// Its records are not those of an asset's change this generation made.
    Unknown(&'static str),
    Change(Box<Moving>, Facts),
    Batch(Box<batch::Interruption>),
}

/// How an operation ends that registers nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The file is where it was.
    Undone,
    /// Neither name has the file any more. Nothing is protected for it: a scan
    /// tells what is there.
    Lost,
    /// The file may be at either name. It stays protected, and recovery looks
    /// at it again.
    Astray,
}

impl Write<'_> {
    /// Whether anything recorded still acts on `path` of `project`, on
    /// anything beneath it or on a directory above it.
    fn asset_path_held(&self, project: i64, root_label: &str, paths: [&str; 2]) -> Result<bool, PersistenceError> {
        let meets = |held: &str| paths.iter().any(|path| relation(path, held, Names::Folded) != Relation::Unrelated);
        let native = self.first_pending_effect(Some(project), root_label, &mut |_, path, source| meets(path) || source.is_some_and(meets))?;
        Ok(native.is_some() || self.recovery_evidence_meets(project, meets)?)
    }

    /// Records that the files of `changes`, all of one project, are about to be
    /// moved, each recognized by its facts, and protects their names from here
    /// on; or refuses all of them, recording nothing.
    pub fn admit_asset_changes(&self, id: &OperationId, root_label: &str, changes: &[(Moving, Facts)]) -> Result<Decided<()>, PersistenceError> {
        // Its own commit, whose confirmation was lost.
        if self.phase_record(id)?.is_some() {
            return Ok(Ok(()));
        }
        let Some(project) = changes.first().map(|(moving, _)| moving.project) else {
            return Err(PersistenceError::Conflict("no change is to be admitted".to_owned()));
        };
        for (moving, _) in changes {
            if let Err(refusal) = holds(self.conn, moving)? {
                return Ok(Err(refusal));
            }
            if self.asset_path_held(project, root_label, [&moving.from, &moving.to])? {
                return Ok(Err(Refusal::code(PATH_PENDING)));
            }
        }
        self.insert_native_operation(&OperationFields {
            id,
            label: LABEL,
            project_id: Some(project),
            root_label,
            private_dir: &private_dir(id),
            registration_context: None,
        })?;
        let contexts: Vec<String> = changes.iter().map(|(moving, facts)| context(moving, facts)).collect();
        self.insert_plan(
            id,
            changes.iter().zip(&contexts).map(|((moving, _), context)| PlannedItem {
                effect: Effect::Move,
                path: &moving.to,
                source_path: Some(&moving.from),
                registration_context: Some(context),
            }),
        )?;
        self.advance(id, Phase::Preparing, Phase::Executing)?;
        for ordinal in 0..changes.len() {
            self.admit_item(id, ordinal as u32)?;
        }
        Ok(Ok(()))
    }

    fn relocate_asset(&self, moving: &Moving, facts: &Facts) -> Result<Value, PersistenceError> {
        let filename = name_of(&moving.to);
        let extension = extension(filename);
        let (kept, into) = match &moving.place {
            Place::Kept => (true, None),
            Place::Into(into) => (false, into.as_ref().map(|into| into.id)),
        };
        self.conn
            .query_row(
                &format!("{RELOCATE} RETURNING {TOLD}"),
                params![
                    moving.project,
                    moving.asset,
                    moving.from,
                    moving.to,
                    filename,
                    extension,
                    media_type(&extension),
                    kept,
                    into,
                    facts.size,
                    iso_timestamp(facts.modified_ms),
                ],
                told,
            )
            .optional()?
            .ok_or_else(|| PersistenceError::Conflict("the asset is not where it was".to_owned()))
    }

    /// Registers that the files of `changes` were moved, each with the facts
    /// it has now, and ends operation `id`: the assets as they are recorded
    /// from here on; or refuses all of them, registering nothing.
    pub fn register_asset_changes(&self, id: &OperationId, changes: &[(Moving, Facts)]) -> Result<Decided<Vec<Value>>, PersistenceError> {
        let phase = self.phase_record(id)?.map(|record| record.phase);
        if phase == Some(Phase::Settled) {
            // Its own commit, whose confirmation was lost.
            return changes.iter().map(|(moving, _)| self.told_asset(moving.asset)).collect::<Result<_, _>>().map(Ok);
        }
        for (moving, _) in changes {
            if let Err(refusal) = holds(self.conn, moving)? {
                return Ok(Err(refusal));
            }
        }
        for ordinal in 0..changes.len() {
            self.record_item(id, ordinal as u32, &outcome(ItemState::Applied, false, None))?;
        }
        let round = self
            .issue_registration(id)?
            .ok_or_else(|| PersistenceError::Conflict(format!("{} has nothing to register", id.as_str())))?;
        let told = changes.iter().map(|(moving, facts)| self.relocate_asset(moving, facts)).collect::<Result<Vec<_>, _>>()?;
        let assets: Vec<i64> = changes.iter().map(|(moving, _)| moving.asset).collect();
        self.conn.execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.as_str(), round.round, round.permit_token, json!({ "assets": assets }).to_string(), now_ms()],
        )?;
        self.settle_registration(id, round.round, Phase::Cleanup, false)?;
        self.settle(id, Phase::Cleanup, COMPLETED)?;
        self.acknowledge(id)?;
        for ((moving, _), told) in changes.iter().zip(&told) {
            let (event, context) = match moving.place {
                Place::Kept => ("asset.renamed", json!({})),
                Place::Into(_) => ("asset.moved", json!({ "destinationCategoryId": told["category_id"] })),
            };
            self.log_asset("info", "activity", event, "Asset activity completed.", moving.project, &context);
        }
        Ok(Ok(told))
    }

    fn told_asset(&self, asset: i64) -> Result<Value, PersistenceError> {
        Ok(self.conn.query_row(&format!("SELECT {TOLD} FROM assets WHERE id = ?1"), [asset], told)?)
    }

    /// A record of the log beside what it is about, which is never undone for
    /// want of it.
    pub(super) fn log_asset(&self, level: &'static str, kind: &'static str, event: &str, message: &str, project: i64, context: &Value) {
        let _ = self.append_log(&Record {
            occurred_at_ms: now_ms(),
            level,
            kind,
            subsystem: "assets".to_owned(),
            event: event.to_owned(),
            message: message.to_owned(),
            project: Some(project),
            correlation: None,
            context: context.to_string(),
        });
    }

    /// Tells the log that the file of an interrupted change was resolved.
    pub fn log_asset_resolved(&self, moving: &Moving, outcome: &str) {
        let context = json!({ "assetId": moving.asset, "outcome": outcome });
        let (level, message) = match outcome {
            KEPT => ("warn", "The file of an interrupted asset change was found under neither of its names."),
            _ => ("info", "An interrupted asset change was resolved."),
        };
        self.log_asset(level, "diagnostic", "asset.interruption.resolved", message, moving.project, &context);
    }

    /// Ends operation `id`, or leaves it to recovery, without registering any
    /// of its files. One that has ended, or was never recorded, stays so.
    pub fn end_asset_changes(&self, id: &OperationId, ending: Ending, why: Option<&str>) -> Result<(), PersistenceError> {
        let Some(phase) = self.phase_record(id)?.map(|record| record.phase).filter(|phase| *phase != Phase::Settled) else { return Ok(()) };
        let (item, settled) = match ending {
            Ending::Undone => (outcome(ItemState::NotApplied, false, why), Some(COMPENSATED)),
            Ending::Lost => (outcome(ItemState::Uncertain, false, why), Some(KEPT)),
            Ending::Astray => (outcome(ItemState::Uncertain, true, why), None),
        };
        for ordinal in self.items(id)?.into_iter().map(|item| item.ordinal) {
            self.record_item(id, ordinal, &item)?;
        }
        match settled {
            Some(outcome) => {
                self.settle(id, phase, outcome)?;
                self.acknowledge(id)
            }
            None if phase == Phase::Executing => self.advance(id, phase, Phase::Attention),
            None => Ok(()),
        }
    }

    /// What operation `id` was about to do, read from its record alone.
    pub fn interrupted_asset_change(&self, id: &OperationId) -> Result<Interrupted, PersistenceError> {
        let Some(record) = self.operation(id)? else { return Ok(Interrupted::Unknown("no such operation")) };
        if record.label != LABEL || record.origin != Origin::Native || record.generation != self.generation() {
            return Ok(Interrupted::Unknown("not an asset's change of this database generation"));
        }
        if record.phase == Phase::Settled {
            return Ok(Interrupted::Settled);
        }
        if let (Some(project), Some(context)) = (record.project_id, &record.registration_context) {
            return Ok(match batch::Interruption::recorded(project, record.phase, context) {
                Some(batch) => Interrupted::Batch(Box::new(batch)),
                None => Interrupted::Unknown("its record does not tell what it does with the files of its assets"),
            });
        }
        let mut items = self.items(id)?;
        let (Some(item), None, Some(project)) = (items.pop(), items.pop(), record.project_id) else {
            return Ok(Interrupted::Unknown("not the change of one file"));
        };
        let change = item
            .source_path
            .filter(|_| item.effect == Effect::Move && matches!(record.phase, Phase::Executing | Phase::Attention))
            .zip(item.registration_context)
            .and_then(|(from, context)| recorded(project, from, item.path, &context));
        Ok(match change {
            Some((moving, facts)) => Interrupted::Change(Box::new(moving), facts),
            None => Interrupted::Unknown("its record does not tell what it changes"),
        })
    }
}

/// How an operation stands in the records.
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    /// It registered its asset, which is recorded so.
    Registered(Value),
    /// It did not, or never began.
    Unregistered,
}

impl Store {
    /// Decides the change `asked`, changing nothing.
    pub fn plan_asset_change(&self, asked: &Asked) -> Result<Decided<Planned>, PersistenceError> {
        plan(&self.conn, asked)
    }

    /// How the change `id` of `asset` stands, after a commit that may have
    /// taken effect.
    pub fn asset_change_standing(&self, id: &OperationId, asset: i64) -> Result<Standing, PersistenceError> {
        let registered = self
            .conn
            .prepare("SELECT 1 FROM native_operations WHERE operation_id = ?1 AND phase = 'settled' AND outcome = ?2")?
            .exists([id.as_str(), COMPLETED])?;
        if !registered {
            return Ok(Standing::Unregistered);
        }
        Ok(Standing::Registered(self.conn.query_row(&format!("SELECT {TOLD} FROM assets WHERE id = ?1"), [asset], told)?))
    }
}

#[cfg(test)]
mod tests;
