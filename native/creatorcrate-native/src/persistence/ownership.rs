//! What the database holds of whose directory a project's directory is: the
//! ownership row of each project (`project_directory_ownership`), and what the
//! adoption of older projects and the cleanup of their manifests
//! ([`crate::ownership`]) have established so far (`app_meta`).
//!
//! **Rows.** No row is unbound. Every change of one names the exact project,
//! token and state, so that a step that has become outdated changes nothing.
//! Each recognizes its own effect, so that one whose commit was not confirmed
//! may be attempted again.
//!
//! **Progress.** Each of the two goes once over the projects there are when it
//! begins, in the order of their ids, and keeps one small record of how far it
//! is ([`Progress`]). A project with something left to tell has one record of
//! its own beside it, and no other has any. A record that cannot be trusted is
//! begun again: every step may be repeated. Its form, keys included, is the one
//! earlier versions of the application wrote and read.
//!
//! **Logging.** What a step establishes is logged in the transaction that
//! records it.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::category::management::MAX_SAFE_INTEGER;
use super::logs::Record;
use super::records::Write;
use super::{PersistenceError, Store, now_ms};

/// One of the two that go over the projects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Adoption,
    Cleanup,
}

/// How many counts a record holds at most.
const COUNTS: usize = 6;

impl Lifecycle {
    /// The key of its record; a project's own is this, `.project.` and its id.
    pub fn key(self) -> &'static str {
        match self {
            Lifecycle::Adoption => "project_ownership.adoption.v1",
            Lifecycle::Cleanup => "legacy_manifest_cleanup.v1",
        }
    }

    /// What its record counts, in the order it is written.
    fn counted(self) -> &'static [&'static str] {
        match self {
            Lifecycle::Adoption => &["bound", "adopted", "completed", "notRequired", "retryable", "recoveryRequired"],
            Lifecycle::Cleanup => &["removed", "tempRemoved", "noManifest", "notRequired"],
        }
    }

    fn prefix(self) -> String {
        format!("{}.project.", self.key())
    }
}

/// How far a lifecycle is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Its one pass is not done.
    pub running: bool,
    /// The last project it is done with.
    pub cursor: i64,
    /// The last project there was as it began: later ones never need it.
    pub upper: i64,
    pub counts: [i64; COUNTS],
}

impl Progress {
    fn awaits(&self, project: i64) -> bool {
        self.running && project > self.cursor && project <= self.upper
    }

    fn counts_json(&self, of: Lifecycle) -> Value {
        of.counted().iter().zip(self.counts).map(|(name, count)| ((*name).to_owned(), Value::from(count))).collect()
    }
}

fn whole(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER as f64).contains(&number)).then_some(number as i64)
}

fn progress_of(of: Lifecycle, stored: &str) -> Option<Progress> {
    let value: Value = serde_json::from_str(stored).ok()?;
    let running = match value.get("phase")?.as_str()? {
        "running" => true,
        "completed" => false,
        _ => return None,
    };
    let mut counts = [0; COUNTS];
    for (count, name) in counts.iter_mut().zip(of.counted()) {
        *count = whole(value.get("counts")?.get(name))?;
    }
    let (cursor, upper) = (whole(value.get("cursor"))?, whole(value.get("upperBound"))?);
    (whole(value.get("version"))? == 1 && cursor <= upper).then_some(Progress { running, cursor, upper, counts })
}

/// Why a project is unresolved to a lifecycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unresolved {
    /// One of [`RETRYABLE`], [`RECOVERY_REQUIRED`], [`NOT_READY`] and
    /// [`RETAINED`].
    pub status: &'static str,
    pub reasons: Vec<String>,
}

/// It could not be looked at: looked at again.
pub const RETRYABLE: &str = "retryable";
/// Adoption: an operator has to decide.
pub const RECOVERY_REQUIRED: &str = "recovery-required";
/// Cleanup: its ownership is not established yet. Looked at again.
pub const NOT_READY: &str = "ownership-not-ready";
/// Cleanup: kept for good, as it holds something or cannot be judged.
pub const RETAINED: &str = "retained";
const UNTRUSTED: &str = "classification-invalid";
/// The most reasons one record holds.
const REASONS: usize = 16;

impl Unresolved {
    pub fn new(status: &'static str, reason: &str) -> Unresolved {
        Unresolved { status, reasons: vec![reason.to_owned()] }
    }

    pub fn reason(&self) -> &str {
        self.reasons.first().map_or("", String::as_str)
    }

    /// Whether the lifecycle looks at the project again by itself.
    fn again(&self) -> bool {
        matches!(self.status, RETRYABLE | NOT_READY)
    }

    /// As stored; one that cannot be trusted proves nothing and is looked at
    /// again.
    fn parse(of: Lifecycle, stored: &str) -> Unresolved {
        Unresolved::trusted(of, stored).unwrap_or_else(|| Unresolved::new(RETRYABLE, UNTRUSTED))
    }

    fn trusted(of: Lifecycle, stored: &str) -> Option<Unresolved> {
        let word = |value: &Value| {
            let text = value.as_str()?;
            let mut bytes = text.bytes();
            (bytes.next()?.is_ascii_lowercase() && text.len() <= 64 && bytes.all(|b| b.is_ascii_lowercase() || b == b'-')).then(|| text.to_owned())
        };
        let value: Value = serde_json::from_str(stored).ok()?;
        let known: &[&'static str] = match of {
            Lifecycle::Adoption => &[RETRYABLE, RECOVERY_REQUIRED],
            Lifecycle::Cleanup => &[RETRYABLE, NOT_READY, RETAINED],
        };
        let status = value.get("status")?.as_str()?;
        let status = known.iter().copied().find(|known| *known == status)?;
        let reasons = match of {
            Lifecycle::Adoption => vec![word(value.get("reason")?)?],
            Lifecycle::Cleanup => value.get("reasons")?.as_array()?.iter().map(word).collect::<Option<Vec<_>>>()?,
        };
        (whole(value.get("version"))? == 1 && (1..=REASONS).contains(&reasons.len())).then_some(Unresolved { status, reasons })
    }

    fn stored(&self, of: Lifecycle, at: &str) -> String {
        let (status, reasons) = (self.status, &self.reasons);
        match of {
            Lifecycle::Adoption => format!("{{\"version\":1,\"status\":\"{status}\",\"reason\":\"{}\",\"updatedAt\":\"{at}\"}}", self.reason()),
            Lifecycle::Cleanup => {
                format!("{{\"version\":1,\"status\":\"{status}\",\"reasons\":{},\"updatedAt\":\"{at}\"}}", Value::from(reasons.as_slice()))
            }
        }
    }
}

/// A project's ownership row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub token: String,
    pub bound: bool,
}

/// What is recorded of one project and its directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    pub project: i64,
    pub directory: Option<String>,
    pub row: Option<Row>,
    /// Why adoption left it, if it did.
    pub unresolved: Option<Unresolved>,
    /// That exactly as it is stored, by which it is recognized later.
    pub revision: Option<String>,
    /// Adoption has not come to it yet.
    pub awaiting: bool,
}

/// One category as the old manifests told it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Category {
    pub name: String,
    pub slug: String,
    pub order: i64,
    pub enabled: bool,
}

/// What the old manifest of a project was made of, as it is now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub project: i64,
    pub title: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub notes: Option<String>,
    pub link: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub categories: Vec<Category>,
    /// Whether a manifest could tell all of it: without, it is more than any
    /// manifest that is read may hold, and was not read.
    pub comparable: bool,
}

/// The most bytes and categories of one project that are compared.
pub const FACTS_BYTES: usize = 1024 * 1024;
pub const FACTS_CATEGORIES: usize = 16 * 1024;

fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare("SELECT value FROM app_meta WHERE key = ?1")?
        .query_row([key], |row| Ok(String::from_utf8_lossy(row.get_ref(0)?.as_bytes_or_null()?.unwrap_or_default()).into_owned()))
        .optional()
}

fn progress(conn: &Connection, of: Lifecycle) -> rusqlite::Result<Option<Progress>> {
    Ok(meta(conn, of.key())?.and_then(|stored| progress_of(of, &stored)))
}

fn row(conn: &Connection, project: i64) -> rusqlite::Result<Option<Row>> {
    conn.prepare("SELECT token, state = 'bound' FROM project_directory_ownership WHERE project_id = ?1")?
        .query_row([project], |row| Ok(Row { token: row.get(0)?, bound: row.get(1)? }))
        .optional()
}

fn holder(conn: &Connection, token: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT project_id FROM project_directory_ownership WHERE token = ?1", [token], |row| row.get(0)).optional()
}

fn directory(conn: &Connection, project: i64) -> rusqlite::Result<Option<Option<String>>> {
    conn.query_row("SELECT project_dir FROM projects WHERE id = ?1", [project], |row| row.get(0)).optional()
}

/// Whether adoption has looked at every project there was when it began. Those
/// it left unresolved do not count against it.
pub(super) fn adopted(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(progress(conn, Lifecycle::Adoption)?.is_some_and(|progress| !progress.running))
}

pub(super) fn subject(conn: &Connection, project: i64) -> rusqlite::Result<Option<Subject>> {
    let Some(directory) = directory(conn, project)? else { return Ok(None) };
    let revision = meta(conn, &format!("{}{project}", Lifecycle::Adoption.prefix()))?;
    Ok(Some(Subject {
        project,
        directory,
        row: row(conn, project)?,
        unresolved: revision.as_deref().map(|stored| Unresolved::parse(Lifecycle::Adoption, stored)),
        revision,
        // Without a record that can be trusted nothing is known to be done.
        awaiting: progress(conn, Lifecycle::Adoption)?.is_none_or(|progress| progress.awaits(project)),
    }))
}

impl Subject {
    /// What the project's page tells of it: `attention` where an operator can
    /// establish its ownership, `unavailable` while that is the application's
    /// to do. From these records alone, so that showing a project costs no
    /// look at its storage.
    pub fn hint(&self) -> Option<&'static str> {
        self.directory.as_ref()?;
        match (&self.unresolved, &self.row) {
            (Some(unresolved), _) if unresolved.status == RECOVERY_REQUIRED => Some("attention"),
            (Some(_), _) => Some("unavailable"),
            (None, Some(row)) if row.bound => None,
            (None, Some(_)) => Some("unavailable"),
            (None, None) if self.awaiting => Some("unavailable"),
            (None, None) => Some("attention"),
        }
    }
}

impl Store {
    pub fn ownership_progress(&self, of: Lifecycle) -> Result<Option<Progress>, PersistenceError> {
        Ok(progress(&self.conn, of)?)
    }

    pub fn ownership_adopted(&self) -> Result<bool, PersistenceError> {
        Ok(adopted(&self.conn)?)
    }

    /// Project `project`, none if there is no such project.
    pub fn ownership_subject(&self, project: i64) -> Result<Option<Subject>, PersistenceError> {
        Ok(subject(&self.conn, project)?)
    }

    /// The project that has `token`, bound or not.
    pub fn ownership_holder(&self, token: &str) -> Result<Option<i64>, PersistenceError> {
        Ok(holder(&self.conn, token)?)
    }

    /// The first project after `cursor` that is not beyond `upper`, archived
    /// ones included.
    pub fn next_project(&self, cursor: i64, upper: i64) -> Result<Option<i64>, PersistenceError> {
        Ok(self
            .conn
            .prepare("SELECT id FROM projects WHERE id > ?1 AND id <= ?2 ORDER BY id ASC LIMIT 1")?
            .query_row([cursor, upper], |row| row.get(0))
            .optional()?)
    }

    /// The projects after `cursor` that `of` looks at again by itself, in the
    /// order of their ids and as many as `found` has room for; how many.
    /// Adoption looks at a token left pending as well, unless an operator has
    /// to decide.
    pub fn revisited_projects(&self, of: Lifecycle, cursor: i64, found: &mut [i64]) -> Result<usize, PersistenceError> {
        let prefix = of.prefix();
        let pending = match of {
            Lifecycle::Adoption => {
                "UNION ALL SELECT project_id, NULL FROM project_directory_ownership
                 WHERE state = 'pending' AND NOT EXISTS (SELECT 1 FROM app_meta WHERE key = ?2 || project_id)"
            }
            Lifecycle::Cleanup => "",
        };
        let mut statement = self.conn.prepare(&format!(
            "SELECT id, stored FROM (
                 SELECT CAST(substr(key, length(?2) + 1) AS INTEGER) AS id, value AS stored FROM app_meta
                 WHERE key GLOB ?2 || '*' AND key = ?2 || CAST(substr(key, length(?2) + 1) AS INTEGER) {pending}
             ) WHERE id > ?1 ORDER BY id ASC"
        ))?;
        let mut rows = statement.query(params![cursor, prefix])?;
        let mut count = 0;
        while count < found.len()
            && let Some(row) = rows.next()?
        {
            let again = match row.get_ref(1)? {
                ValueRef::Null => true,
                stored => Unresolved::parse(of, stored.as_str().unwrap_or_default()).again(),
            };
            if again {
                found[count] = row.get(0)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// What the old manifest of `project` was made of, none if there is no
    /// such project.
    pub fn manifest_facts(&self, project: i64) -> Result<Option<Facts>, PersistenceError> {
        const TEXTS: &str = "title, slug, description, notes, patreon_url, created_at, updated_at";
        let bytes = TEXTS.split(", ").map(|name| format!("coalesce(octet_length({name}), 0)")).collect::<Vec<_>>().join(" + ");
        let limit = FACTS_BYTES as i64;
        let size: Option<i64> = self.conn.query_row(&format!("SELECT {bytes} FROM projects WHERE id = ?1"), [project], |row| row.get(0)).optional()?;
        let Some(size) = size else { return Ok(None) };
        let (listed, named): (i64, i64) = self.conn.query_row(
            "SELECT count(*), coalesce(sum(octet_length(display_name) + octet_length(directory_slug)), 0) FROM project_asset_categories WHERE project_id = ?1",
            [project],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if size > limit || named > limit || listed > FACTS_CATEGORIES as i64 {
            return Ok(Some(Facts { project, ..Facts::default() }));
        }
        let mut facts = self.conn.query_row(&format!("SELECT {TEXTS} FROM projects WHERE id = ?1"), [project], |row| {
            Ok(Facts {
                project,
                title: row.get(0)?,
                slug: row.get(1)?,
                description: row.get(2)?,
                notes: row.get(3)?,
                link: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
                categories: Vec::with_capacity(listed.unsigned_abs() as usize),
                comparable: true,
            })
        })?;
        let mut statement = self.conn.prepare(
            "SELECT display_name, directory_slug, display_order, enabled FROM project_asset_categories
             WHERE project_id = ?1 ORDER BY display_order ASC, id ASC",
        )?;
        let mut rows = statement.query([project])?;
        while let Some(row) = rows.next()? {
            facts.categories.push(Category { name: row.get(0)?, slug: row.get(1)?, order: row.get(2)?, enabled: row.get::<_, i64>(3)? == 1 });
        }
        Ok(Some(facts))
    }
}

/// How persisting a token as pending ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Kept,
    /// The project has another row, or is gone.
    Changed,
    /// Another project has the token.
    Taken,
}

/// What a step of adoption established about a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Bound,
    Adopted,
    Completed,
    NotRequired,
    Retryable(&'static str),
    RecoveryRequired(&'static str),
}

impl Outcome {
    /// Where it is counted ([`Lifecycle::counted`]).
    fn counted(self) -> usize {
        match self {
            Outcome::Bound => 0,
            Outcome::Adopted => 1,
            Outcome::Completed => 2,
            Outcome::NotRequired => 3,
            Outcome::Retryable(_) => 4,
            Outcome::RecoveryRequired(_) => 5,
        }
    }

    fn unresolved(self) -> Option<Unresolved> {
        match self {
            Outcome::Retryable(reason) => Some(Unresolved::new(RETRYABLE, reason)),
            Outcome::RecoveryRequired(reason) => Some(Unresolved::new(RECOVERY_REQUIRED, reason)),
            _ => None,
        }
    }
}

/// What a step of cleanup established about a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Manifests, and other files of the old writer, that were removed.
    pub removed: i64,
    pub others: i64,
    pub no_manifest: bool,
    pub not_required: bool,
    pub unresolved: Option<Unresolved>,
}

/// Which kind of kept file a record of [`RETAINED`] is counted as.
fn retained_as(reasons: &[String]) -> &'static str {
    let any = |suffix: &str| reasons.iter().any(|reason| reason.ends_with(suffix));
    if any("-divergent") {
        "retainedDivergent"
    } else if any("-unsafe") {
        "retainedUnsafe"
    } else {
        "retainedInvalid"
    }
}

/// What a step was part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sweep {
    /// The one pass, which goes on to the next project with it.
    Pass,
    Revisit,
}

fn timestamp() -> String {
    crate::authentication::service::iso_timestamp(now_ms()).unwrap_or_default()
}

impl Write<'_> {
    fn save_progress(&self, of: Lifecycle, progress: &Progress) -> Result<(), PersistenceError> {
        let phase = if progress.running { "running" } else { "completed" };
        // Written as text, so that its members keep the order they always had.
        let counts: Vec<String> = of.counted().iter().zip(progress.counts).map(|(name, count)| format!("\"{name}\":{count}")).collect();
        self.set_meta(
            of.key(),
            &format!(
                "{{\"version\":1,\"phase\":\"{phase}\",\"cursor\":{},\"upperBound\":{},\"counts\":{{{}}},\"updatedAt\":\"{}\"}}",
                progress.cursor,
                progress.upper,
                counts.join(","),
                timestamp()
            ),
        )
    }

    fn set_unresolved(&self, of: Lifecycle, project: i64, unresolved: Option<&Unresolved>) -> Result<(), PersistenceError> {
        let key = format!("{}{project}", of.prefix());
        match unresolved {
            Some(unresolved) => self.set_meta(&key, &unresolved.stored(of, &timestamp())),
            None => {
                self.conn.prepare("DELETE FROM app_meta WHERE key = ?1")?.execute([key])?;
                Ok(())
            }
        }
    }

    /// Logs what the projects' ownership came to, as a diagnostic.
    pub fn log_ownership(&self, level: &'static str, event: &str, message: &str, project: Option<i64>, context: &Value) -> Result<(), PersistenceError> {
        self.append_log(&Record {
            occurred_at_ms: now_ms(),
            level,
            kind: "diagnostic",
            subsystem: "projects".to_owned(),
            event: event.to_owned(),
            message: message.to_owned(),
            project,
            correlation: None,
            context: context.to_string(),
        })
    }

    /// Begins both lifecycles in a database that holds no trustworthy record of
    /// them, and forgets the projects that are gone.
    pub fn begin_ownership(&self) -> Result<(), PersistenceError> {
        for of in [Lifecycle::Adoption, Lifecycle::Cleanup] {
            if progress(self.conn, of)?.is_none() {
                let upper = self.conn.query_row("SELECT coalesce(max(id), 0) FROM projects", [], |row| row.get(0))?;
                self.save_progress(of, &Progress { running: true, cursor: 0, upper, counts: [0; COUNTS] })?;
            }
            self.conn.execute(
                "DELETE FROM app_meta WHERE key GLOB ?1 || '*' AND CAST(substr(key, length(?1) + 1) AS INTEGER) NOT IN (SELECT id FROM projects)",
                [of.prefix()],
            )?;
        }
        Ok(())
    }

    /// Records the token a project's marker is about to hold, or already does.
    pub fn keep_pending(&self, project: i64, token: &str) -> Result<Pending, PersistenceError> {
        if let Some(found) = row(self.conn, project)? {
            return Ok(if !found.bound && found.token == token { Pending::Kept } else { Pending::Changed });
        }
        if holder(self.conn, token)?.is_some() {
            return Ok(Pending::Taken);
        }
        if directory(self.conn, project)?.is_none() {
            return Ok(Pending::Changed);
        }
        self.conn.execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'pending')", params![project, token])?;
        Ok(Pending::Kept)
    }

    /// Binds exactly the project's pending `token`; whether it is bound to it.
    pub fn bind_pending(&self, project: i64, token: &str) -> Result<bool, PersistenceError> {
        let bound = self.conn.execute(
            "UPDATE project_directory_ownership SET state = 'bound' WHERE project_id = ?1 AND token = ?2 AND state = 'pending'",
            params![project, token],
        )?;
        Ok(bound == 1 || self.is_bound(project, token)?)
    }

    /// Whether the project is bound to `token` now.
    pub fn is_bound(&self, project: i64, token: &str) -> Result<bool, PersistenceError> {
        Ok(row(self.conn, project)?.is_some_and(|found| found.bound && found.token == token))
    }

    /// Removes exactly the project's pending `token`.
    pub fn drop_pending(&self, project: i64, token: &str) -> Result<(), PersistenceError> {
        self.conn.execute(
            "DELETE FROM project_directory_ownership WHERE project_id = ?1 AND token = ?2 AND state = 'pending'",
            params![project, token],
        )?;
        Ok(())
    }

    /// Goes on past `project` where the pass still expects it.
    fn go_past(&self, of: Lifecycle, sweep: Sweep, project: i64, add: impl FnOnce(&mut [i64; COUNTS])) -> Result<bool, PersistenceError> {
        let Some(mut now) = progress(self.conn, of)? else { return Ok(false) };
        if sweep == Sweep::Pass {
            if !now.awaits(project) {
                return Ok(false);
            }
            now.cursor = project;
        }
        let before = now;
        add(&mut now.counts);
        if sweep == Sweep::Pass || now != before {
            self.save_progress(of, &now)?;
        }
        Ok(true)
    }

    /// Records what a step of adoption established, with the binding it
    /// completes; whether it holds. Nothing is written of a binding that can no
    /// longer be completed.
    pub fn settle_adoption(&self, sweep: Sweep, project: i64, bind: Option<&str>, outcome: Outcome) -> Result<bool, PersistenceError> {
        if let Some(token) = bind
            && !self.bind_pending(project, token)?
        {
            return Ok(false);
        }
        let of = Lifecycle::Adoption;
        if sweep == Sweep::Pass && !self.go_past(of, sweep, project, |counts| counts[outcome.counted()] += 1)? {
            return Ok(true);
        }
        // A project that is gone meanwhile leaves nothing behind.
        let unresolved = outcome.unresolved().filter(|_| directory(self.conn, project).is_ok_and(|found| found.is_some()));
        self.set_unresolved(of, project, unresolved.as_ref())?;
        match (outcome, unresolved) {
            (Outcome::Adopted | Outcome::Completed, _) => {
                let how = if outcome == Outcome::Adopted { "adopted" } else { "completed" };
                self.log_ownership("info", "projects.ownership.adopted", "Project directory ownership established.", Some(project), &json!({ "outcome": how }))?;
            }
            (_, Some(unresolved)) => self.log_ownership(
                if unresolved.status == RETRYABLE { "warn" } else { "error" },
                "projects.ownership.unresolved",
                "Project directory ownership could not be established automatically.",
                Some(project),
                &json!({ "status": unresolved.status, "reason": unresolved.reason() }),
            )?,
            _ => {}
        }
        Ok(true)
    }

    /// Records what a step of cleanup established.
    pub fn settle_cleanup(&self, sweep: Sweep, project: i64, cleaned: &Cleaned) -> Result<(), PersistenceError> {
        let of = Lifecycle::Cleanup;
        let known = directory(self.conn, project)?.is_some();
        let unresolved = cleaned.unresolved.as_ref().filter(|_| known);
        let pass = sweep == Sweep::Pass;
        let expected = self.go_past(of, sweep, project, |counts| {
            counts[0] += cleaned.removed;
            counts[1] += cleaned.others;
            counts[2] += i64::from(pass && cleaned.no_manifest);
            counts[3] += i64::from(pass && cleaned.not_required);
        })?;
        if pass && !expected {
            return Ok(());
        }
        let before = meta(self.conn, &format!("{}{project}", of.prefix()))?.map(|stored| Unresolved::parse(of, &stored));
        self.set_unresolved(of, project, unresolved)?;
        if cleaned.removed + cleaned.others > 0 {
            self.log_ownership(
                "info",
                "projects.legacy_manifest.removed",
                "Redundant legacy project manifest removed.",
                Some(project),
                &json!({ "removed": cleaned.removed, "tempRemoved": cleaned.others }),
            )?;
        }
        if let Some(unresolved) = unresolved.filter(|unresolved| before.as_ref() != Some(unresolved)) {
            let (level, message) = if unresolved.status == RETAINED {
                ("info", "Legacy project manifest retained: it is not a proven duplicate of the current project.")
            } else {
                ("warn", "Legacy project manifest cleanup deferred for this project.")
            };
            let context = json!({ "status": unresolved.status, "reasons": unresolved.reasons });
            self.log_ownership(level, "projects.legacy_manifest.unresolved", message, Some(project), &context)?;
        }
        Ok(())
    }

    /// Ends the pass of `of`, once it has no project left.
    pub fn end_ownership_pass(&self, of: Lifecycle) -> Result<(), PersistenceError> {
        let Some(mut now) = progress(self.conn, of)?.filter(|progress| progress.running) else { return Ok(()) };
        (now.running, now.cursor) = (false, now.upper);
        self.save_progress(of, &now)?;
        let counts = now.counts_json(of);
        match of {
            Lifecycle::Adoption => self.log_ownership(
                "info",
                "projects.ownership.adoption_pass_completed",
                "Project ownership adoption pass completed.",
                None,
                &json!({ "counts": counts }),
            ),
            Lifecycle::Cleanup => self.log_ownership(
                "info",
                "projects.legacy_manifest.cleanup_pass_completed",
                "Legacy project manifest cleanup pass completed.",
                None,
                &json!({ "counts": counts, "current": self.left_by_cleanup()? }),
            ),
        }
    }

    /// How many projects cleanup has something to tell of, by what it is.
    fn left_by_cleanup(&self) -> Result<Value, PersistenceError> {
        let mut left = json!({ "retryable": 0, "ownershipNotReady": 0, "retainedDivergent": 0, "retainedInvalid": 0, "retainedUnsafe": 0 });
        let of = Lifecycle::Cleanup;
        let mut statement = self.conn.prepare("SELECT value FROM app_meta WHERE key GLOB ?1 || '*'")?;
        let mut rows = statement.query([of.prefix()])?;
        while let Some(row) = rows.next()? {
            let unresolved = Unresolved::parse(of, row.get_ref(0)?.as_str().unwrap_or_default());
            let kind = match unresolved.status {
                RETRYABLE => "retryable",
                NOT_READY => "ownershipNotReady",
                _ => retained_as(&unresolved.reasons),
            };
            left[kind] = (left[kind].as_i64().unwrap_or_default() + 1).into();
        }
        Ok(left)
    }

    /// Records that an operator has to decide about `project`, or with `None`
    /// that nothing is left to decide.
    pub fn set_adoption(&self, project: i64, reason: Option<&'static str>) -> Result<(), PersistenceError> {
        let unresolved = reason.map(|reason| Unresolved::new(RECOVERY_REQUIRED, reason));
        self.set_unresolved(Lifecycle::Adoption, project, unresolved.as_ref())
    }

    /// Forgets why adoption left `project`, only while that is stored exactly
    /// as `revision` and the project is bound to `token`: whether it did.
    pub fn retire_adoption(&self, project: i64, revision: &str, token: &str) -> Result<bool, PersistenceError> {
        let retired = self.conn.execute(
            "DELETE FROM app_meta WHERE key = ?1 AND value = ?2 AND EXISTS (
                 SELECT 1 FROM project_directory_ownership WHERE project_id = ?3 AND state = 'bound' AND token = ?4)",
            params![format!("{}{project}", Lifecycle::Adoption.prefix()), revision, project, token],
        )?;
        Ok(retired == 1)
    }
}

#[cfg(test)]
pub(crate) mod tests;
