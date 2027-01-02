//! The record of the generated-image rebuild ([`super::REBUILD_KEY`]) as the
//! worker that makes the images advances it: its one form, and each step of a
//! run as one transaction.
//!
//! **Fenced.** A step names the run it belongs to. It is written only while
//! that run is the one recorded and its policy is the one in effect, both read
//! in the transaction that writes, so a worker overtaken by a Settings save, a
//! rebuild a user asks for or a repair never overwrites what replaced its run.
//!
//! **Repeatable.** A checkpoint states where the run stands, not what was
//! added to it: one written twice is written once.
//!
//! **Trusted whole or not at all.** A stored text that is no complete record
//! says nothing of which images are right. It fails every step, and
//! [`Write::recover_rebuild`] replaces it with a run that visits every image.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{PREVIEWABLE, Policy, REBUILD_KEY, random_id, rebuilt};
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, Store};
use crate::specification::json::{Node, Shape, validate};

/// The most bytes of a stored record that are read: several times what the
/// longest one the application writes takes.
pub const RECORD_BYTES: i64 = 16 * 1024;
/// The most failures a record keeps.
pub const FAILURES: usize = 8;
/// The most UTF-16 code units of what a record says of a failure.
pub const MESSAGE_UNITS: usize = 180;
/// The most images one page tells.
pub const IMAGES_PAGE: i64 = 32;
/// The most bytes of a page that another image is still added to.
const PAGE_BYTES: usize = 32 * 1024;
const REPAIR: &str = "publication-repair";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Queued,
    Running,
    Completed,
    CompletedWithFailures,
    Failed,
}

impl Phase {
    const EVERY: [(Phase, &'static str); 5] = [
        (Phase::Queued, "queued"),
        (Phase::Running, "running"),
        (Phase::Completed, "completed"),
        (Phase::CompletedWithFailures, "completed_with_failures"),
        (Phase::Failed, "failed"),
    ];

    fn named(name: &str) -> Option<Phase> {
        Phase::EVERY.into_iter().find(|(_, known)| *known == name).map(|(phase, _)| phase)
    }

    fn name(self) -> &'static str {
        Phase::EVERY[self as usize].1
    }

    fn active(self) -> bool {
        matches!(self, Phase::Queued | Phase::Running)
    }
}

/// An image that could not be made, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub asset: i64,
    pub message: String,
}

impl Failure {
    /// Reads `node`, whose asset is its member `asset`.
    pub fn parse(node: Node<'_>, asset: &str) -> Option<Failure> {
        let [asset, message] = node.fields([asset, "message"]);
        let message = message?.string().filter(|message| short(message))?;
        Some(Failure { asset: natural(asset)?, message })
    }
}

/// Whether `message` is one a record keeps.
pub fn short(message: &str) -> bool {
    message.encode_utf16().count() <= MESSAGE_UNITS
}

/// A count or an identity, as every number of the application is.
pub fn natural(node: Option<Node<'_>>) -> Option<i64> {
    node?.value().as_i64().filter(|value| (0..=MAX_SAFE_INTEGER).contains(value))
}

/// Where a run stands: the last image it is done with, and what became of
/// those up to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub cursor: i64,
    pub attempted: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub skipped: i64,
    pub failures: Vec<Failure>,
}

impl Progress {
    /// Whether a run that stood at `self` can stand at `next`.
    fn precedes(&self, next: &Progress) -> bool {
        next.cursor >= self.cursor
            && next.attempted >= self.attempted
            && next.succeeded >= self.succeeded
            && next.failed >= self.failed
            && next.skipped >= self.skipped
            && next.attempted == next.succeeded + next.failed
            && next.failures.starts_with(&self.failures)
    }
}

/// One run as it is recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Rebuild {
    run: String,
    mode: &'static str,
    phase: Phase,
    previous: Option<Policy>,
    target: Policy,
    reconcile_all: bool,
    upper: i64,
    total: i64,
    progress: Progress,
    /// Whether it makes publications that are missing or damaged.
    repair: bool,
    /// Whether it may have made images beyond its cursor.
    started: bool,
    error: Option<String>,
}

const RENDITION: Shape = Shape::Object(&[("format", Shape::Leaf), ("webpQuality", Shape::Leaf), ("maxDimension", Shape::Leaf)]);
const POLICY: Shape = Shape::Object(&[("thumbnail", RENDITION), ("preview", RENDITION)]);

impl Rebuild {
    pub(super) const AUTOMATIC: &'static str = "automatic";
    pub(super) const MANUAL: &'static str = "manual";

    /// The record `text` is, if it is a complete one.
    fn parse(text: &str) -> Option<Rebuild> {
        validate(text.as_bytes(), &|| false).ok()?;
        let root = Node::root(text.as_bytes());
        let [version, run, mode, phase, previous, target] =
            root.fields(["version", "runId", "mode", "phase", "previousPolicy", "targetPolicy"]);
        let [reconcile_all, cursor, upper, total, attempted, succeeded, failed, skipped, failures] = root.fields([
            "reconcileAll", "cursor", "upperBound", "total", "attempted", "succeeded", "failed", "skipped", "failures",
        ]);
        let [reason, started, error] = root.fields(["reason", "started", "runnerError"]);
        let policy = |node: Node<'_>| Policy::recorded(&node.pruned(&POLICY));
        let previous = previous?;
        let failures = failures.filter(Node::is_array)?;
        let record = Rebuild {
            run: run?.string().filter(|run| !run.is_empty())?,
            mode: [Rebuild::AUTOMATIC, Rebuild::MANUAL].into_iter().find(|known| mode.and_then(|mode| mode.string()).as_deref() == Some(known))?,
            phase: Phase::named(&phase?.string()?)?,
            previous: if previous.raw() == b"null" { None } else { Some(policy(previous)?) },
            target: policy(target?)?,
            reconcile_all: reconcile_all?.value().as_bool()?,
            upper: natural(upper)?,
            total: natural(total)?,
            progress: Progress {
                cursor: natural(cursor)?,
                attempted: natural(attempted)?,
                succeeded: natural(succeeded)?,
                failed: natural(failed)?,
                skipped: natural(skipped)?,
                failures: failures.elements().map(|failure| Failure::parse(failure, "assetId")).collect::<Option<_>>()?,
            },
            repair: reason.and_then(|reason| reason.string()).as_deref() == Some(REPAIR),
            started: started.is_some_and(|started| started.value() == Value::Bool(true)),
            error: error.and_then(|error| error.string()).filter(|error| short(error)),
        };
        (version?.value().as_f64() == Some(1.0) && record.progress.cursor <= record.upper && record.progress.failures.len() <= FAILURES)
            .then_some(record)
    }

    /// As it is stored. The application compares policies as it serializes
    /// them, so the order of the members is part of the form.
    fn json(&self) -> String {
        let text = |text: &str| Value::from(text).to_string();
        let Progress { cursor, attempted, succeeded, failed, skipped, failures } = &self.progress;
        let failures: Vec<String> =
            failures.iter().map(|failure| format!(r#"{{"assetId":{},"message":{}}}"#, failure.asset, text(&failure.message))).collect();
        let mut json = format!(
            r#"{{"version":1,"runId":{},"mode":"{}","phase":"{}","previousPolicy":{},"targetPolicy":{},"reconcileAll":{},"cursor":{cursor},"upperBound":{},"total":{},"attempted":{attempted},"succeeded":{succeeded},"failed":{failed},"skipped":{skipped},"failures":[{}]"#,
            text(&self.run),
            self.mode,
            self.phase.name(),
            self.previous.as_ref().map_or_else(|| "null".to_owned(), Policy::json),
            self.target.json(),
            self.reconcile_all,
            self.upper,
            self.total,
            failures.join(","),
        );
        if self.repair {
            json.push_str(&format!(r#","reason":"{REPAIR}""#));
        }
        if self.started {
            json.push_str(r#","started":true"#);
        }
        if let Some(error) = &self.error {
            json.push_str(&format!(r#","runnerError":{}"#, text(error)));
        }
        json.push('}');
        json
    }
}

/// The text stored under `key`; `Some(None)` where what is stored is no text
/// or longer than any record.
pub fn bounded_record(conn: &Connection, key: &str) -> Result<Option<Option<String>>, PersistenceError> {
    let sql = "SELECT CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END FROM app_meta WHERE key = ?1";
    Ok(conn.query_row(sql, params![key, RECORD_BYTES], |row| row.get(0)).optional()?)
}

/// The recorded run; `Err` where what is stored is none.
fn recorded(conn: &Connection) -> Result<Result<Option<Rebuild>, ()>, PersistenceError> {
    Ok(match bounded_record(conn, REBUILD_KEY)? {
        None => Ok(None),
        Some(text) => text.as_deref().and_then(Rebuild::parse).map(Some).ok_or(()),
    })
}

/// How a repair of publications was admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// As a new run that visits every image.
    Queued,
    /// By a run that is still to start and visits every image as well.
    Covered,
    /// Not: a started run that a user asked for is left to end first.
    Deferred,
}

impl Admission {
    pub fn name(self) -> &'static str {
        match self {
            Admission::Queued => "queued",
            Admission::Covered => "covered",
            Admission::Deferred => "deferred",
        }
    }
}

impl Write<'_> {
    fn policy_in_effect(&self) -> Result<Policy, PersistenceError> {
        Ok(Policy::of(&self.image_values()?))
    }

    fn save_rebuild(&self, rebuild: &Rebuild) -> Result<(), PersistenceError> {
        self.set_meta(REBUILD_KEY, &rebuild.json())
    }

    /// How many images a rebuild visits now, and the last of them.
    fn rebuilt_images(&self) -> Result<(i64, i64), PersistenceError> {
        let sql = format!("SELECT COUNT(*), COALESCE(MAX(a.id), 0) FROM assets a JOIN projects p ON p.id = a.project_id WHERE {}", rebuilt());
        Ok(self.conn.query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
    }

    /// Records a new run in place of any other.
    pub(super) fn record_run(
        &self,
        mode: &'static str,
        previous: Option<Policy>,
        target: Policy,
        reconcile_all: bool,
        repair: bool,
    ) -> Result<(), PersistenceError> {
        let (total, upper) = self.rebuilt_images()?;
        self.save_rebuild(&Rebuild {
            run: random_id()?,
            mode,
            phase: Phase::Queued,
            previous,
            target,
            reconcile_all,
            upper,
            total,
            progress: Progress::default(),
            repair,
            started: false,
            error: None,
        })
    }

    /// Takes up what an earlier process, or an earlier worker of this one,
    /// left: what is no record, and a run for another policy than the one in
    /// effect, are replaced by one that visits every image, and an unfinished
    /// or failed run is queued again. An automatic run begins anew if
    /// `restart_automatic`: it passes over what is right already. Whether the
    /// record changed.
    pub fn recover_rebuild(&self, restart_automatic: bool) -> Result<bool, PersistenceError> {
        let policy = self.policy_in_effect()?;
        let mut rebuild = match recorded(self.conn)? {
            Err(()) => {
                self.record_run(Rebuild::AUTOMATIC, None, policy, true, false)?;
                return Ok(true);
            }
            Ok(Some(rebuild)) if rebuild.phase.active() || rebuild.phase == Phase::Failed => rebuild,
            Ok(_) => return Ok(false),
        };
        if rebuild.target != policy {
            self.record_run(Rebuild::AUTOMATIC, Some(rebuild.target), policy, true, false)?;
            return Ok(true);
        }
        if rebuild.phase != Phase::Failed && rebuild.mode == Rebuild::AUTOMATIC && restart_automatic {
            (rebuild.total, rebuild.upper) = self.rebuilt_images()?;
            rebuild.progress = Progress::default();
        }
        (rebuild.phase, rebuild.error) = (Phase::Queued, None);
        self.save_rebuild(&rebuild)?;
        Ok(true)
    }

    /// The run `run` while it is the recorded one and may go on.
    fn current_rebuild(&self, run: &str) -> Result<Option<Rebuild>, PersistenceError> {
        let rebuild = recorded(self.conn)?
            .map_err(|()| PersistenceError::Conflict("the generated-image rebuild record is invalid".to_owned()))?
            .filter(|rebuild| rebuild.run == run && rebuild.phase.active());
        Ok(rebuild)
    }

    /// Changes `run` as `change` says while it is in `phase`, the recorded one
    /// and of the policy in effect; whether that was written.
    fn advance_rebuild(&self, run: &str, phase: Phase, change: impl FnOnce(&mut Rebuild)) -> Result<bool, PersistenceError> {
        let Some(mut rebuild) = self.current_rebuild(run)?.filter(|rebuild| rebuild.phase == phase) else {
            return Ok(false);
        };
        if rebuild.target != self.policy_in_effect()? {
            return Ok(false);
        }
        change(&mut rebuild);
        self.save_rebuild(&rebuild)?;
        Ok(true)
    }

    /// Starts a queued run, recording that from now on it may have made images
    /// beyond its cursor: whatever replaces it has to look at all of them.
    pub fn claim_rebuild(&self, run: &str) -> Result<bool, PersistenceError> {
        self.advance_rebuild(run, Phase::Queued, |rebuild| (rebuild.phase, rebuild.started) = (Phase::Running, true))
    }

    /// Records where a running run stands. One that does not follow from where
    /// it stood fails the transaction.
    pub fn checkpoint_rebuild(&self, run: &str, progress: Progress) -> Result<bool, PersistenceError> {
        let mut follows = true;
        let written = self.advance_rebuild(run, Phase::Running, |rebuild| {
            follows = progress.cursor <= rebuild.upper && rebuild.progress.precedes(&progress);
            rebuild.progress = progress;
        })?;
        if follows { Ok(written) } else { Err(PersistenceError::Conflict("the checkpoint does not follow from the rebuild's last one".to_owned())) }
    }

    /// Ends a running run that is done with every image.
    pub fn finish_rebuild(&self, run: &str) -> Result<bool, PersistenceError> {
        self.advance_rebuild(run, Phase::Running, |rebuild| {
            rebuild.phase = if rebuild.progress.failed > 0 { Phase::CompletedWithFailures } else { Phase::Completed };
        })
    }

    /// Records that the worker gave `run` up, and why; a later start takes it
    /// up again. What replaced it meanwhile is not the one that failed.
    pub fn fail_rebuild(&self, run: &str, error: &str) -> Result<bool, PersistenceError> {
        let Some(mut rebuild) = self.current_rebuild(run)? else { return Ok(false) };
        (rebuild.phase, rebuild.error) = (Phase::Failed, Some(error.to_owned()));
        self.save_rebuild(&rebuild)?;
        Ok(true)
    }

    /// Has every image looked at again under the policy in effect because some
    /// have no publication that can be trusted. An unfinished automatic run is
    /// replaced, and what it began from stays the baseline of the new one.
    pub(in crate::persistence) fn queue_publication_repair(&self) -> Result<Admission, PersistenceError> {
        let active = recorded(self.conn)?.ok().flatten().filter(|rebuild| rebuild.phase.active());
        let policy = self.policy_in_effect()?;
        let baseline = match active {
            Some(rebuild)
                if rebuild.target == policy
                    && rebuild.phase == Phase::Queued
                    && rebuild.progress.cursor == 0
                    && !rebuild.started
                    && (rebuild.mode == Rebuild::MANUAL || rebuild.repair) =>
            {
                return Ok(Admission::Covered);
            }
            Some(rebuild) if rebuild.mode == Rebuild::MANUAL => return Ok(Admission::Deferred),
            Some(rebuild) => rebuild.previous,
            None => Some(policy.clone()),
        };
        self.record_run(Rebuild::AUTOMATIC, baseline, policy, true, true)?;
        Ok(Admission::Queued)
    }
}

impl Store {
    /// The recorded run as it is stored, and whether its policy is the one in
    /// effect; `Err` where what is stored is no record.
    pub fn rebuild_standing(&self) -> Result<Result<Option<(String, bool)>, ()>, PersistenceError> {
        Ok(match recorded(&self.conn)? {
            Err(()) => Err(()),
            Ok(None) => Ok(None),
            Ok(Some(rebuild)) => {
                let policy = Policy::of(&super::image_values(&self.conn)?);
                Ok(Some((rebuild.json(), rebuild.target == policy)))
            }
        })
    }

    /// The next images a rebuild visits after `cursor` and up to `upper`, in
    /// the order of their identities; none once there are no more.
    pub fn rebuild_page(&self, cursor: i64, upper: i64) -> Result<Vec<Value>, PersistenceError> {
        let sql = format!(
            "SELECT a.id, a.project_id, a.extension, a.source_animated, a.is_present, a.relative_path, a.size_bytes, a.modified_at
             FROM assets a JOIN projects p ON p.id = a.project_id WHERE {} AND a.id > ?1 AND a.id <= ?2 ORDER BY a.id ASC LIMIT ?3",
            rebuilt()
        );
        let mut statement = self.conn.prepare(&sql)?;
        let mut rows = statement.query([cursor, upper, IMAGES_PAGE])?;
        let (mut page, mut bytes) = (Vec::new(), 0);
        while bytes < PAGE_BYTES
            && let Some(row) = rows.next()?
        {
            let image = json!({
                "id": row.get::<_, i64>(0)?,
                "project_id": row.get::<_, i64>(1)?,
                "extension": row.get::<_, String>(2)?,
                "source_animated": row.get::<_, Option<i64>>(3)?,
                "is_present": row.get::<_, i64>(4)?,
                "relative_path": row.get::<_, String>(5)?,
                "size_bytes": row.get::<_, Option<i64>>(6)?,
                "modified_at": row.get::<_, Option<String>>(7)?,
            });
            bytes += image.to_string().len();
            page.push(image);
        }
        Ok(page)
    }
}

/// Up to `limit` images an older cache could have publications of, after
/// `cursor` and up to `upper`. Whether an image is present, and the standing of
/// its project, do not count: what was made of it is still its own.
pub(in crate::persistence) fn previewable_page(
    conn: &Connection,
    cursor: i64,
    upper: i64,
    limit: i64,
) -> Result<Vec<(i64, i64)>, PersistenceError> {
    let sql = format!(
        "SELECT a.id, a.project_id FROM assets a JOIN projects p ON p.id = a.project_id
         WHERE {PREVIEWABLE} AND a.id > ?1 AND a.id <= ?2 ORDER BY a.id ASC LIMIT ?3"
    );
    let mut statement = conn.prepare(&sql)?;
    let page = statement.query_map([cursor, upper, limit], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(page.collect::<rusqlite::Result<_>>()?)
}

/// The last image an older cache could have publications of, or 0.
pub(in crate::persistence) fn last_previewable(conn: &Connection) -> Result<i64, PersistenceError> {
    let sql = format!("SELECT COALESCE(MAX(a.id), 0) FROM assets a JOIN projects p ON p.id = a.project_id WHERE {PREVIEWABLE}");
    Ok(conn.query_row(&sql, [], |row| row.get(0))?)
}

#[cfg(test)]
mod tests;
