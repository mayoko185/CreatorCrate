//! Whether the index of generated images can be trusted, and what has to be
//! done until it can ([`PUBLICATION_LIFECYCLE_KEY`]).
//!
//! **How the index came to be** is its mode, never inferred from the tables:
//! an `upgrade` imports, once, what an older cache holds on disk, image by
//! image up to the last one there was when it began; a `restore` left the
//! index empty and a `reset` followed a record that was none, and after either
//! the images are made again and nothing is imported. The index is complete
//! once the phase is `completed`: until then an image without a publication
//! may only be one that was not imported yet.
//!
//! **A need for repair** says that some image has no publication that can be
//! trusted. It is written with what gives rise to it, an import that could not
//! be made or a candidate given up, and it is settled with the rebuild that
//! answers it. Each is one transaction, so no interruption loses a need or
//! answers it twice.
//!
//! What lies on disk is looked at by the application and never here.

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

use super::{Installed, Publication};
use crate::authentication::service::iso_timestamp;
use crate::persistence::creation::Decided;
use crate::persistence::records::Write;
use crate::persistence::settings::rebuild::{Admission, bounded_record, last_previewable, natural, previewable_page};
use crate::persistence::{PUBLICATION_LIFECYCLE_KEY, PersistenceError, Store, now_ms};
use crate::specification::json::{Node, validate};

/// The most images one page of the import tells.
pub const IMPORT_PAGE: i64 = 32;

/// What became of one image of the import, and whether it needs a repair.
const OUTCOMES: [(&str, bool); 11] = [
    (IMPORTED, false),
    // A writer had already published it.
    (ALREADY_PUBLISHED, false),
    // A candidate has it, whose recovery decides.
    (RECOVERY_PENDING, false),
    (GONE, false),
    ("missing", true),
    ("malformed", true),
    ("unreadable", true),
    ("invalid", true),
    ("incomplete", true),
    (STALE, true),
    ("unnormalizable", true),
];
pub const IMPORTED: &str = "imported";
const ALREADY_PUBLISHED: &str = "alreadyPublished";
const RECOVERY_PENDING: &str = "recoveryPending";
const GONE: &str = "gone";
const STALE: &str = "stale";

/// The outcome named `name`, if there is one.
pub fn outcome(name: &str) -> Option<&'static str> {
    OUTCOMES.iter().find(|(known, _)| *known == name).map(|(known, _)| *known)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Upgrade,
    Restore,
    Reset,
}

impl Mode {
    const EVERY: [(Mode, &'static str); 3] = [(Mode::Upgrade, "upgrade"), (Mode::Restore, "restore"), (Mode::Reset, "reset")];
}

/// The record of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lifecycle {
    mode: Mode,
    completed: bool,
    cursor: i64,
    upper: i64,
    repair_required: bool,
    /// In the order of [`OUTCOMES`].
    counts: [i64; OUTCOMES.len()],
}

impl Lifecycle {
    /// What a Restore, or a record that was none, leaves: nothing to import,
    /// and every image to be looked at again.
    pub fn regeneration(mode: Mode) -> Lifecycle {
        Lifecycle { mode, completed: true, cursor: 0, upper: 0, repair_required: true, counts: Default::default() }
    }

    fn parse(text: &str) -> Option<Lifecycle> {
        validate(text.as_bytes(), &|| false).ok()?;
        let [version, mode, phase, cursor, upper, repair_required, counts] =
            Node::root(text.as_bytes()).fields(["version", "mode", "phase", "cursor", "upperBound", "repairRequired", "counts"]);
        let mode = mode?.string()?;
        let counted = counts?.fields(OUTCOMES.map(|(name, _)| name));
        let mut counts = [0; OUTCOMES.len()];
        for (count, node) in counts.iter_mut().zip(counted) {
            *count = natural(node)?;
        }
        let record = Lifecycle {
            mode: Mode::EVERY.into_iter().find(|(_, known)| *known == mode)?.0,
            completed: match phase?.string()?.as_str() {
                "completed" => true,
                "running" => false,
                _ => return None,
            },
            cursor: natural(cursor)?,
            upper: natural(upper)?,
            repair_required: repair_required?.value().as_bool()?,
            counts,
        };
        (version?.value().as_f64() == Some(1.0) && record.cursor <= record.upper && (record.mode == Mode::Upgrade || record.completed))
            .then_some(record)
    }

    /// As it is stored at `now`.
    pub fn json(&self, now: &str) -> String {
        let mode = Mode::EVERY[self.mode as usize].1;
        let counts: Map<String, Value> = OUTCOMES.iter().zip(self.counts).map(|((name, _), count)| ((*name).to_owned(), count.into())).collect();
        json!({
            "version": 1,
            "mode": mode,
            "phase": if self.completed { "completed" } else { "running" },
            "cursor": self.cursor,
            "upperBound": self.upper,
            "repairRequired": self.repair_required,
            "counts": counts,
            "updatedAt": now,
        })
        .to_string()
    }

    /// Whether the import still goes on.
    fn importing(&self) -> bool {
        self.mode == Mode::Upgrade && !self.completed
    }
}

/// The record; `Err` where what is stored is none.
fn recorded(conn: &Connection) -> Result<Result<Option<(Lifecycle, String)>, ()>, PersistenceError> {
    Ok(match bounded_record(conn, PUBLICATION_LIFECYCLE_KEY)? {
        None => Ok(None),
        Some(text) => text.and_then(|text| Some((Lifecycle::parse(&text)?, text))).map(Some).ok_or(()),
    })
}

impl Store {
    /// The record as it is stored; `Err` where what is stored is none.
    pub fn publication_lifecycle(&self) -> Result<Result<Option<String>, ()>, PersistenceError> {
        Ok(recorded(&self.conn)?.map(|record| record.map(|(_, text)| text)))
    }

    /// The next images of the import after `cursor` and up to `upper`.
    pub fn import_page(&self, cursor: i64, upper: i64) -> Result<Vec<Value>, PersistenceError> {
        let page = previewable_page(&self.conn, cursor, upper, IMPORT_PAGE)?;
        Ok(page.into_iter().map(|(asset, project)| json!({ "id": asset, "project_id": project })).collect())
    }
}

impl Write<'_> {
    /// The record and the text it is stored as; one that is none fails the
    /// transaction.
    fn stored_lifecycle(&self) -> Result<Option<(Lifecycle, String)>, PersistenceError> {
        recorded(self.conn)?.map_err(|()| PersistenceError::Conflict("the record of the generated images' index is invalid".to_owned()))
    }

    fn lifecycle(&self) -> Result<Option<Lifecycle>, PersistenceError> {
        Ok(self.stored_lifecycle()?.map(|(lifecycle, _)| lifecycle))
    }

    /// Stores `lifecycle`; the text it is stored as.
    fn save_lifecycle(&self, lifecycle: &Lifecycle) -> Result<String, PersistenceError> {
        let now = iso_timestamp(now_ms()).ok_or_else(|| PersistenceError::Conflict("the clock tells no time".to_owned()))?;
        let text = lifecycle.json(&now);
        self.conn.execute(
            "INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![PUBLICATION_LIFECYCLE_KEY, text],
        )?;
        Ok(text)
    }

    /// The record as it is stored, made where there is none: without one the
    /// one import begins, which ends with the last image there is now, since
    /// those that come later are published by their writer. A record that is
    /// none proves nothing of what was imported, so nothing is imported on its
    /// word.
    pub fn initialize_lifecycle(&self) -> Result<String, PersistenceError> {
        match recorded(self.conn)? {
            Ok(Some((_, text))) => Ok(text),
            Ok(None) => self.save_lifecycle(&Lifecycle {
                mode: Mode::Upgrade,
                completed: false,
                cursor: 0,
                upper: last_previewable(self.conn)?,
                repair_required: false,
                counts: Default::default(),
            }),
            Err(()) => self.save_lifecycle(&Lifecycle::regeneration(Mode::Reset)),
        }
    }

    /// Decides one image of the import and goes on to it, at once with the
    /// publication found for it, if it can be installed. A source that an
    /// unsettled operation protects tells nothing of what was made from it, so
    /// that image is made again instead. The record as it is then stored and
    /// what was decided; nothing where the import is beyond the image or over.
    pub fn import_step(
        &self,
        asset: i64,
        found: Result<&Publication, &'static str>,
        root_label: &str,
    ) -> Result<Option<(String, &'static str)>, PersistenceError> {
        let Some(mut lifecycle) = self.lifecycle()?.filter(|lifecycle| lifecycle.importing() && asset > lifecycle.cursor && asset <= lifecycle.upper)
        else {
            return Ok(None);
        };
        let decided = match found {
            Err(outcome) => outcome,
            Ok(publication) => match self.install_publication(publication, root_label)? {
                Ok(Installed::Installed) => IMPORTED,
                Ok(Installed::AlreadyPublished) => ALREADY_PUBLISHED,
                Ok(Installed::IntentPending) => RECOVERY_PENDING,
                Ok(Installed::Gone) => GONE,
                Err(_) => STALE,
            },
        };
        let at = OUTCOMES.iter().position(|(name, _)| *name == decided).expect("an outcome of the import");
        lifecycle.counts[at] += 1;
        lifecycle.repair_required |= OUTCOMES[at].1;
        lifecycle.cursor = asset;
        lifecycle.completed = asset == lifecycle.upper;
        Ok(Some((self.save_lifecycle(&lifecycle)?, decided)))
    }

    /// Ends the import once no image is left to it: the last ones may have
    /// been deleted since it began. The record as it is then stored.
    pub fn complete_import(&self) -> Result<Option<String>, PersistenceError> {
        let Some((mut lifecycle, text)) = self.stored_lifecycle()? else { return Ok(None) };
        if !lifecycle.importing() || !previewable_page(self.conn, lifecycle.cursor, lifecycle.upper, 1)?.is_empty() {
            return Ok(Some(text));
        }
        lifecycle.completed = true;
        lifecycle.cursor = lifecycle.upper;
        self.save_lifecycle(&lifecycle).map(Some)
    }

    /// Records that some image needs a repair; whether there is a record.
    pub fn require_publication_repair(&self) -> Result<bool, PersistenceError> {
        let Some(mut lifecycle) = self.lifecycle()? else { return Ok(false) };
        if !lifecycle.repair_required {
            lifecycle.repair_required = true;
            self.save_lifecycle(&lifecycle)?;
        }
        Ok(true)
    }

    /// Gives up the candidate `intent_id` and records the repair that needs;
    /// `false`, writing nothing, where it has the asset no more. With `source`,
    /// what the candidate was made from, it is kept while that is protected:
    /// a file in the middle of a move tells nothing of the candidate.
    pub fn abandon_publication_intent(
        &self,
        (project, asset, intent_id): (i64, i64, &str),
        source: Option<&str>,
        root_label: &str,
    ) -> Result<Decided<bool>, PersistenceError> {
        // Asked first: a refusal commits the transaction, and what is another
        // owner's now is not this one's to keep back.
        let owned = "SELECT 1 FROM generated_image_publication_intents WHERE project_id = ?1 AND asset_id = ?2 AND intent_id = ?3";
        if !self.conn.prepare(owned)?.exists(params![project, asset, intent_id])? {
            return Ok(Ok(false));
        }
        if source.is_some()
            && let Some(refusal) = self.publication_withheld(project, asset, source, root_label)?
            && refusal.code == super::PATH_PENDING
        {
            return Ok(Err(refusal));
        }
        self.require_publication_repair()?;
        Ok(Ok(self.remove_intent(project, asset, intent_id)?))
    }

    /// Answers a recorded need with a rebuild, once the index is complete: an
    /// image without a publication says nothing before that. A need that is
    /// deferred stays recorded. `None` where there is nothing to answer.
    pub fn admit_publication_repair(&self) -> Result<Option<Admission>, PersistenceError> {
        let Some(mut lifecycle) = self.lifecycle()?.filter(|lifecycle| lifecycle.completed && lifecycle.repair_required) else {
            return Ok(None);
        };
        let admission = self.queue_publication_repair()?;
        if admission != Admission::Deferred {
            lifecycle.repair_required = false;
            self.save_lifecycle(&lifecycle)?;
        }
        Ok(Some(admission))
    }
}

#[cfg(test)]
mod tests;
