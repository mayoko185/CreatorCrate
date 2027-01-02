//! The catalogue rows and records of a conversion (`crate::convert`): what its
//! originals may have done to them, the one transaction that registers what it
//! did, and what its recovery reads and records.
//!
//! **The registration** is that of `applyAssetConversions` in
//! `src/data/asset-repository.js`, in one transaction with the round's receipt
//! and settlement: moved originals keep their rows, and with them their tags,
//! release attachments and every other reference; deleted ones lose theirs; a
//! source replaced in place keeps its row and becomes a new source; a new file
//! gets a row of its own. Each row records what was read of the settled file, so
//! the next scan finds nothing to change. All of it, or none.
//!
//! **A prompt edit** registers as conversions in place do, which is what
//! `applyAssetPromptEdits` does: every row stays, and becomes a new source. What
//! the row says of a generated output stays too, and by its digest it no longer
//! tells of the file, which is then nobody's to replace unasked. The application
//! compares the size and time the row had as the edit began; here the file
//! itself was compared, by all of its bytes, as it was replaced, so a scan that
//! corrects them meanwhile is no reason to refuse.
//!
//! **A refusal closes the round** in the transaction that refused it, instead of
//! recording it for a later retry: what was refused is taken back
//! (`crate::convert::recovery`), so there is nothing to ask for again.

use std::borrow::Cow;

use rusqlite::{OptionalExtension as _, named_params, params};
use serde_json::{Value, json};

use super::PersistenceError;
use super::assets::batch::IN_PUBLISHED;
use super::generated::{ASSET, Decided, Registered};
use super::projects::COMPENSATED;
use super::records::{Effect, ItemOutcome, ItemState, OperationId, OperationRecord, Origin, Phase, Write};
use super::registration::RegistrationRequest;
use super::scan::{Categories, Placed};

/// The label of a conversion's durable operation.
pub const LABEL: &str = "Convert";
/// That of a prompt edit's (`crate::convert::prompts`).
pub const PROMPTS: &str = "Workflow Prompt";

/// That of a Watermark that deletes its sources (`crate::watermark::production`),
/// whose rows are the generated ones (`super::generated`) and the deletion of
/// its sources' rows.
pub const REMOVING: &str = "Watermark and delete sources";

/// Whether `label` is of an operation that is registered by its own job alone,
/// in one transaction, and taken back otherwise.
pub fn rewrites(label: &str) -> bool {
    label == LABEL || label == PROMPTS || label == REMOVING
}

/// What one operation labelled `label` is called in a sentence.
pub fn noun(label: &str) -> &'static str {
    match label {
        PROMPTS => "prompt edit",
        REMOVING => "Watermark run",
        _ => "conversion",
    }
}

/// `Number.MAX_SAFE_INTEGER`, the bound the application keeps a source
/// generation within.
const MAX_SAFE: i64 = 9_007_199_254_740_991;
/// What the categories of a project may take while paths are placed in them.
const CATEGORY_BYTES: usize = 1 << 20;
/// The items a recovery reads at once.
pub const PAGE: usize = 8;

/// What became of the source of a conversion that has a file of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Original<'c> {
    Kept,
    Moved { path: &'c str, size_bytes: u64, modified_at: &'c str },
    Deleted,
}

/// One conversion as its rows are to record it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change<'c> {
    pub asset: i64,
    pub source: &'c str,
    /// Where the image is, which is `source` for one that took its place.
    pub output: &'c str,
    /// The item that published it.
    pub ordinal: u32,
    pub size_bytes: u64,
    pub modified_at: &'c str,
    pub source_animated: Option<bool>,
    pub provenance: Option<&'c str>,
    pub original: Original<'c>,
}

/// The conversions of one registration, by their place: read one at a time, so
/// that no copy of them is made for the transaction.
pub type Changes<'a> = &'a dyn Fn(usize) -> Option<Change<'a>>;

/// A recorded item that an interrupted or refused conversion may have carried
/// out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreturned {
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source: Option<String>,
    pub state: ItemState,
    /// Of a capture, the slot its file was recorded in.
    pub slot: Option<String>,
    /// Of a capture without one, the slots recorded for other files of its name.
    pub others: Vec<String>,
    /// The SHA-256 and size of what the item placed at `path`.
    pub holds: Option<(String, u64)>,
}

/// What taking an item back came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Nothing of it is left: the project is as it was before it.
    Returned,
    /// It could not be, for this reason, and stays protected.
    Astray(String),
}

/// What the records say of a conversion whose recovery begins.
#[derive(Debug)]
pub enum Interrupted {
    /// It is registered, has not begun or has ended: what is left of it is
    /// private, and the shared cleanup's (`crate::generated::cleanup`).
    Shared,
    /// Nothing of it is registered, nor will be: it is taken back.
    Withdrawn(Box<Interruption>),
    Unknown(&'static str),
}

#[derive(Debug)]
pub struct Interruption {
    pub record: OperationRecord,
    pub project: i64,
    /// The project's directory and the token of its established ownership.
    pub directory: String,
    pub owner: String,
}

/// The path as the application writes it, whose storage may have held names
/// with a backslash.
pub(super) const SEPARATED: &str = "replace(relative_path, '\\', '/')";

impl Write<'_> {
    /// The assets among `assets` that a published release of `project` has.
    pub fn published_assets(&self, project: i64, assets: impl Iterator<Item = i64>) -> Result<Vec<i64>, PersistenceError> {
        let mut statement = self.conn.prepare(IN_PUBLISHED)?;
        let mut published = Vec::new();
        for asset in assets {
            self.check_interrupted()?;
            if statement.exists(params![asset, project])? {
                published.push(asset);
            }
        }
        published.sort_unstable();
        Ok(published)
    }

    /// Whether the catalogue of `project` has a row at exactly `path`.
    pub fn records_asset_at(&self, project: i64, path: &str) -> Result<bool, PersistenceError> {
        Ok(self.recorded_assets()?.exists(params![project, path])?)
    }

    /// The lookup of [`Write::records_asset_at`], prepared once for many paths.
    pub fn recorded_assets(&self) -> Result<rusqlite::Statement<'_>, PersistenceError> {
        Ok(self.conn.prepare("SELECT 1 FROM assets WHERE project_id = ?1 AND relative_path = ?2")?)
    }

    /// Registers the round `request` of a conversion once, with the rows of
    /// `changes`, and moves its operation on to `next`; or refuses it, and
    /// closes the round (see the module documentation).
    pub fn register_conversions(&self, request: &RegistrationRequest, next: Phase, changes: Changes<'_>) -> Result<Registered, PersistenceError> {
        let id = &request.operation_id;
        self.register_round(request, next, &|label, project, _| {
            if label != LABEL && label != PROMPTS {
                return Err(PersistenceError::Conflict(format!("{}: a {label:?} operation is not a conversion", id.as_str())));
            }
            let moves = |change: Change<'_>| change.output != change.source || change.original != Original::Kept;
            if label == PROMPTS && (0..).map_while(changes).any(moves) {
                return Err(PersistenceError::Conflict(format!("{}: a prompt edit leaves every image in its place", id.as_str())));
            }
            self.conversions(id, request.round, project, changes)
        })
    }

    fn conversions(&self, id: &OperationId, round: u32, project: i64, changes: Changes<'_>) -> Decided<usize> {
        if !self.project_exists(project)? {
            return Ok(Err("the project no longer exists".to_owned()));
        }
        let all = || (0..).map_while(changes);
        let published: usize = self.conn.query_row(
            "SELECT count(*) FROM native_operation_items
             WHERE operation_id = ?1 AND registered_round = ?2 AND state = 'applied' AND effect IN ('publish', 'replace')",
            params![id.as_str(), round],
            |row| row.get::<_, i64>(0),
        )? as usize;
        let count = all().count();
        if published != count || count == 0 {
            return Err(PersistenceError::Conflict(format!("{}: {count} conversions are registered for {published} published", id.as_str())));
        }
        let Ok(categories) = Categories::of(self.conn, project, CATEGORY_BYTES)? else {
            return Err(PersistenceError::Conflict("the project's categories outgrow what their paths are placed with".to_owned()));
        };
        let mut placed = Placed::default();

        // Decided again here, where no release can be published meanwhile.
        let deleted = all().filter(|change| change.original == Original::Deleted).map(|change| change.asset);
        let protected = self.published_assets(project, deleted)?;
        if !protected.is_empty() {
            return Ok(Err(published_refusal(&protected)));
        }
        // What leaves a path goes first: a row may take one that another gives up.
        let mut moving = self.conn.prepare(&format!(
            "UPDATE assets
             SET relative_path = :path, filename = :filename, extension = :extension, mime_type = :mime,
                 category_id = :category, nested_path = :nested, size_bytes = :size, modified_at = :modified,
                 is_present = 1, last_seen_at = datetime('now'), missing_since = NULL, updated_at = datetime('now')
             WHERE project_id = :project AND id = :asset AND {SEPARATED} = :source"
        ))?;
        let mut deleting = self
            .conn
            .prepare(&format!("DELETE FROM assets WHERE project_id = :project AND id = :asset AND {SEPARATED} = :source"))?;
        for change in all() {
            self.check_interrupted()?;
            let changed = match change.original {
                Original::Kept => continue,
                Original::Moved { path, size_bytes, modified_at } => {
                    let (category, nested) = placed.place(&categories, path);
                    let (filename, extension) = named(path);
                    self.refusing(moving.execute(named_params! {
                        ":path": path, ":filename": filename, ":extension": extension,
                        ":mime": crate::scan::walk::media_type(&extension), ":category": category, ":nested": nested,
                        ":size": size_bytes as i64, ":modified": modified_at,
                        ":project": project, ":asset": change.asset, ":source": change.source,
                    }))?
                }
                Original::Deleted => Ok(deleting.execute(named_params! { ":project": project, ":asset": change.asset, ":source": change.source })?),
            };
            match changed {
                Ok(1) => {}
                Ok(_) => return Ok(Err(format!("asset {} is no longer recorded at {:?}", change.asset, crate::specification::shown(change.source)))),
                Err(refusal) => return Ok(Err(refusal)),
            }
        }
        // A replaced source is a new one: its facts and its generation change
        // together, or a later scan would find something to correct.
        let mut replacing = self.conn.prepare(&format!(
            "UPDATE assets
             SET size_bytes = :size, modified_at = :modified, source_animated = :animated,
                 source_generation = source_generation + 1, is_present = 1, last_seen_at = datetime('now'),
                 missing_since = NULL, updated_at = datetime('now')
             WHERE project_id = :project AND id = :asset AND {SEPARATED} = :source AND is_present = 1
               AND source_generation < {MAX_SAFE}"
        ))?;
        let mut inserting = self.conn.prepare(
            "INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type,
                 size_bytes, modified_at, source_animated, is_present, last_seen_at, missing_since, generated_output_provenance)
             VALUES (:project, :path, :category, :nested, :filename, :extension, :mime, :size, :modified, :animated, 1,
                 datetime('now'), NULL, :provenance)
             RETURNING id",
        )?;
        for change in all() {
            self.check_interrupted()?;
            let (size, animated) = (change.size_bytes as i64, change.source_animated);
            let asset = if change.output == change.source {
                let changed = replacing.execute(named_params! {
                    ":size": size, ":modified": change.modified_at, ":animated": animated,
                    ":project": project, ":asset": change.asset, ":source": change.source,
                })?;
                if changed != 1 {
                    return Ok(Err(format!("asset {} is no longer the source that was replaced", change.asset)));
                }
                change.asset
            } else {
                let (category, nested) = placed.place(&categories, change.output);
                let (filename, extension) = named(change.output);
                let inserted = inserting.query_row(
                    named_params! {
                        ":project": project, ":path": change.output, ":category": category, ":nested": nested,
                        ":filename": filename, ":extension": extension, ":mime": crate::scan::walk::media_type(&extension),
                        ":size": size, ":modified": change.modified_at, ":animated": animated, ":provenance": change.provenance,
                    },
                    |row| row.get::<_, i64>(0),
                );
                match self.refusing(inserted)? {
                    Ok(asset) => asset,
                    Err(refusal) => return Ok(Err(refusal)),
                }
            };
            self.record_identity(id, round, change.ordinal, ASSET, asset)?;
        }
        Ok(Ok(count))
    }

    /// What is to become of the conversion `id` whose job has ended, or cannot
    /// go on. One that was not registered never will be from here on: its open
    /// round is closed in this transaction, before anything is taken back.
    pub fn withdraw_conversion(&self, id: &OperationId) -> Result<Interrupted, PersistenceError> {
        let Some(mut record) = self.operation(id)? else { return Ok(Interrupted::Unknown("there is no such operation")) };
        if !rewrites(&record.label) || record.origin != Origin::Native || record.generation != self.generation {
            return Ok(Interrupted::Unknown("it is nothing of this database that is taken back"));
        }
        if matches!(record.phase, Phase::Settled | Phase::Preparing)
            || record.registration_round > 0 && self.receipt(id, record.registration_round)?.is_some()
        {
            return Ok(Interrupted::Shared);
        }
        if record.registration_round > 0 && !record.registration_closed() {
            let state = self.operation_state(id)?;
            self.close_round(id, &state, record.phase)?;
            record = self.operation(id)?.ok_or_else(|| PersistenceError::Conflict(format!("{} is gone", id.as_str())))?;
        }
        let Some(project) = record.project_id else { return Ok(Interrupted::Unknown("it names no project")) };
        let directory = self.catalogue_project(project)?.and_then(|project| project.directory);
        let owner = self.project_ownership(project)?.filter(|(_, bound)| *bound).map(|(token, _)| token);
        let (Some(directory), Some(owner)) = (directory, owner) else {
            return Ok(Interrupted::Unknown("its project has no directory of established ownership"));
        };
        Ok(Interrupted::Withdrawn(Box::new(Interruption { record, project, directory, owner })))
    }

    /// The next items of `id` that may have been carried out, from the last to
    /// the first, below ordinal `before`.
    pub fn unreturned_items(&self, id: &OperationId, before: Option<u32>) -> Result<Vec<Unreturned>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT ordinal, effect, path, source_path, state, retained_slot,
                    CASE WHEN effect <> 'capture' AND json_valid(registration_context) THEN json_extract(registration_context, '$.sha256') END,
                    CASE WHEN effect <> 'capture' AND json_valid(registration_context) THEN json_extract(registration_context, '$.size_bytes') END
             FROM native_operation_items
             WHERE operation_id = ?1 AND ordinal < ?2 AND (state IN ('applied', 'uncertain') OR pending = 1)
             ORDER BY ordinal DESC LIMIT ?3",
        )?;
        let mut rows = statement.query(params![id.as_str(), before.map_or(i64::MAX, i64::from), PAGE as i64])?;
        let mut items = Vec::with_capacity(PAGE);
        while let Some(row) = rows.next()? {
            let text = |column: usize| row.get::<_, String>(column);
            let (effect, state) = (text(1)?, text(4)?);
            let (Some(effect), Some(state)) = (Effect::parse(&effect), ItemState::parse(&state)) else {
                return Err(PersistenceError::Conflict(format!("{}: an item is {state} of {effect}", id.as_str())));
            };
            let holds = row.get::<_, Option<String>>(6)?.zip(row.get::<_, Option<i64>>(7)?.and_then(|size| u64::try_from(size).ok()));
            items.push(Unreturned {
                ordinal: row.get(0)?,
                effect,
                path: text(2)?,
                source: row.get(3)?,
                state,
                slot: row.get(5)?,
                others: Vec::new(),
                holds,
            });
        }
        for item in items.iter_mut().filter(|item| item.effect == Effect::Capture && item.slot.is_none()) {
            item.others = self.slots_of_name(id, &item.path)?;
        }
        Ok(items)
    }

    /// The slots that hold files of the name `path` has, in any directory.
    fn slots_of_name(&self, id: &OperationId, path: &str) -> Result<Vec<String>, PersistenceError> {
        let mut statement = self
            .conn
            .prepare("SELECT path, retained_slot FROM native_operation_items WHERE operation_id = ?1 AND retained_slot IS NOT NULL")?;
        let mut rows = statement.query([id.as_str()])?;
        let mut slots = Vec::new();
        while let Some(row) = rows.next()? {
            if file_name(row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?) == file_name(path) {
                slots.push(row.get(1)?);
            }
        }
        Ok(slots)
    }

    /// Records what taking each of `endings` back came to.
    pub fn end_items(&self, id: &OperationId, endings: &[(u32, Ended)]) -> Result<(), PersistenceError> {
        for (ordinal, ended) in endings {
            match ended {
                Ended::Returned => self.record_item(
                    id,
                    *ordinal,
                    &ItemOutcome {
                        state: ItemState::NotApplied,
                        stage_name: None,
                        stage_length: None,
                        retained_slot: None,
                        retained_kind: None,
                        pending: false,
                        detail: Some("taken back".to_owned()),
                    },
                )?,
                Ended::Astray(why) => {
                    self.conn.execute(
                        "UPDATE native_operation_items SET pending = 1, detail = ?3 WHERE operation_id = ?1 AND ordinal = ?2",
                        params![id.as_str(), ordinal, crate::filesystem::workspace::noted(format_args!("{why}"))],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Ends the withdrawn conversion `id`, or, with something `left` of it,
    /// leaves it for a later look: the outcome it ended with.
    pub fn end_withdrawal(&self, id: &OperationId, left: bool) -> Result<Option<&'static str>, PersistenceError> {
        let Some(record) = self.operation(id)? else { return Err(PersistenceError::Conflict(format!("{} is gone", id.as_str()))) };
        match (record.phase, left) {
            (Phase::Settled, _) => Ok(Some(COMPENSATED)),
            (Phase::Attention, true) => Ok(None),
            (phase, true) => self.advance(id, phase, Phase::Attention).map(|()| None),
            (phase, false) => {
                self.settle(id, phase, COMPENSATED)?;
                self.acknowledge(id)?;
                let context = json!({ "operation": id.as_str(), "outcome": COMPENSATED });
                self.log_withdrawn(&record, &context);
                Ok(Some(COMPENSATED))
            }
        }
    }

    fn log_withdrawn(&self, record: &OperationRecord, context: &Value) {
        let message = format!("A {} that was not registered was taken back: the project's files are as they were.", noun(&record.label));
        let event = match record.label.as_str() {
            PROMPTS => "prompt_edit.withdrawn",
            REMOVING => "watermark.withdrawn",
            _ => "conversion.withdrawn",
        };
        if let Some(project) = record.project_id {
            self.log_asset("info", "diagnostic", event, &message, project, context);
        }
    }

    /// Whether `asset` is present in `project` at `source`.
    pub fn selected_at(&self, project: i64, asset: i64, source: &str) -> Result<bool, PersistenceError> {
        let found = self
            .conn
            .query_row(
                &format!("SELECT {SEPARATED} = ?3 AND is_present = 1 FROM assets WHERE project_id = ?1 AND id = ?2"),
                params![project, asset, source],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.unwrap_or(false))
    }
}

/// Why originals that a published release has are not deleted, as the
/// application says it.
pub fn published_refusal(assets: &[i64]) -> String {
    let assets: Vec<String> = assets.iter().map(i64::to_string).collect();
    format!("Assets associated with a published release cannot be deleted: {}.", assets.join(", "))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The file name of `path` and its extension in lower case, as
/// `deriveExtensionFromFilename` reads it.
fn named(path: &str) -> (&str, Cow<'_, str>) {
    let name = file_name(path);
    let extension = name.rfind('.').filter(|dot| *dot > 0).map_or("", |dot| &name[dot + 1..]);
    (name, Cow::Owned(extension.to_lowercase()))
}
