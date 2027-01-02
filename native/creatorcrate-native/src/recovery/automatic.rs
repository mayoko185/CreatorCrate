//! The automatic resumption of recovery across checks (K4): what one pass of
//! recovery had to leave, because its storage did not answer, the database
//! was contended, its capacity was in use or its session ended, is taken up
//! again by the session itself, with no client, browser or request.
//!
//! **Authority.** The composition's own: the database it owns, the projects
//! root it was granted and the operations' durable records. What a client
//! reads of a project and proves before it submits a check is read and proven
//! here instead, every time: its stored directory, that it is not archived,
//! and that the directory's ownership marker holds the token its established
//! ownership records ([`Composition::proven_scope`]). Nothing a client once
//! sent is kept or reused. Everything after that is the recovery "Check again"
//! runs (`super::generated`), under the same ownership, permits, claims and
//! writer-owned recording, so what a check would refuse, keep or never replay
//! is refused, kept and never replayed here.
//!
//! **What is resumed** is decided from the typed conditions of an attempt,
//! never from its messages ([`standing`]). A condition that may pass without
//! anyone acting ([`Cause`]) defers the operation, or its whole project where
//! the storage or its ownership is in question, with a growing, capped pause.
//! Everything else ends the automatic attempts at that operation: evidence
//! that contradicts itself, authority the records do not give, and decisions
//! that are the user's. It is then looked at again only once its records or
//! its project's standing changed, by whoever changed them. Each session
//! attempts every eligible operation at least once, so an obligation an
//! earlier process left is found again without any note of it.
//!
//! **Nothing durable is added.** What was attempted and when to try again
//! lives in this process alone, bounded by [`REMEMBERED`]; losing it costs one
//! further attempt. An attempt that storage prevents records nothing, so the
//! records, and what a Backup of them can be restored over, stay as they were.
//!
//! **Bounds.** Unsettled operations are discovered a page at a time through
//! the session's read service ([`Store::obligations`]), whatever their number,
//! and entered in batches of one project ([`BATCH`]). At most [`LANES`]
//! projects are prepared and [`ENTERED`] attempted at once.
//!
//! **Nothing is held up.** Storage is first proven on a thread of its own, so
//! storage that never returns holds no worker, job or operation. An attempt is
//! a background job (`crate::jobs`, "Background entry"): no queue place, no
//! project grant, refused while one is held. Between attempts nothing of a
//! project or an operation is held at all.
//!
//! **Lifetime.** One generation at a time: a schedule belongs to the
//! generation it was discovered in and is discarded whole when the composition
//! serves another. While a Restore is prepared, installed or not yet adopted,
//! nothing is entered (`crate::restore`), and the reads that discover are
//! refused. Retirement ends the schedule; the jobs it entered settle or are
//! accounted for as any other job of the session.
//!
//! **Not resumed.** An operation of another generation, whose records are only
//! observed; one whose rounds only a client registers, which no production
//! producer makes; and a refused registration, whose retry is a decision.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jobs::{
    BackgroundRefused, Completion, Continuation, Engine, Execution, Identity, JobState, Next, Resource, Wait,
};
use crate::persistence::obligations::{Obligation, Page, Position, ProjectStanding};
use crate::persistence::records::{OperationId, Origin, Phase};
use crate::reads::Reads;

use super::generated::{Adopting, Checking};
use super::job::{Composition, Outcome, Project, Registrations, Unproven};
use super::{Condition, Report};

/// Unsettled operations one discovery page looks at.
const PAGE: u32 = 64;
/// Adopted operations one attempt recovers, one after another. A native one is
/// attempted alone, as it is entered as a job of its own.
const BATCH: usize = 16;
/// Projects whose storage is being proven or that are being attempted.
const LANES: usize = 4;
/// Attempts entered at once: fewer than the engine's workers, so storage that
/// stops answering during them never takes every worker.
pub(crate) const ENTERED: usize = 2;
/// Operations whose last attempt is remembered. Beyond them no further
/// operation is attempted until one settles, rather than any being attempted
/// again without its pause.
const REMEMBERED: usize = 7 << 10;
/// How long after a complete look at the records the next one begins, unless
/// something is due earlier.
const REDISCOVERY: Duration = Duration::from_secs(30);
/// The pause of the schedule while something it waits for may end at any
/// moment, and the longest pause, which bounds how late it sees another
/// generation or the end of a session nothing else tells it of.
const TURN: Duration = Duration::from_millis(20);
const IDLE: Duration = Duration::from_secs(1);

/// Why an attempt may succeed later without anyone acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// The project's storage does not answer.
    Storage,
    /// The project's directory is not proven its own. Only the proof is tried
    /// again, which is how a change of it is noticed.
    Unproven,
    /// A database failure that may pass.
    Database,
    /// Capacity in use.
    Capacity,
    /// Another job owns the operation or holds the project's grant.
    Owned,
    /// The attempt was stopped before it was done, as for a Restore.
    Stopped,
    /// A restoration was refused, as by an occupied target or another
    /// operation's pending effect, or what is left over could not be removed:
    /// tried a few times only.
    Refused,
    /// The attempt ended without saying why: tried a few times only.
    Unexplained,
}

impl Cause {
    /// The first pause and the longest.
    fn pauses(self) -> (Duration, Duration) {
        let (first, longest) = match self {
            Cause::Storage => (1, 60),
            Cause::Unproven => (5, 300),
            Cause::Database => (1, 300),
            Cause::Capacity | Cause::Owned => (1, 30),
            Cause::Stopped => (1, 5),
            Cause::Refused | Cause::Unexplained => (15, 300),
        };
        (Duration::from_secs(first), Duration::from_secs(longest))
    }

    /// The pause after `attempts` consecutive attempts ended so.
    fn pause(self, attempts: u32) -> Duration {
        let (first, longest) = self.pauses();
        first.saturating_mul(1 << attempts.saturating_sub(1).min(16)).min(longest)
    }

    /// After how many attempts in a row nothing more is tried.
    fn limit(self) -> Option<u32> {
        matches!(self, Cause::Refused | Cause::Unexplained).then_some(3)
    }
}

/// Why nothing more is attempted until the records or the project change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// The evidence contradicts itself, or a failure that repeating does not
    /// address.
    Contradicted,
    /// The records or the storage do not authorize acting.
    Unauthorized,
    /// What is left is the user's to decide.
    Decision,
}

/// What one attempt established about one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Settled,
    Deferred(Cause),
    Ended(Ended),
}

/// The standing `report` leaves its operation in. A contradiction stops it
/// whatever else holds; otherwise anything that may pass is waited for before
/// what is left is taken as final. Every condition is named, so a new one is
/// classified before it can be built.
fn standing(report: &Report) -> Standing {
    if report.phase == Phase::Settled {
        return Standing::Settled;
    }
    let failure = |recoverable: bool| {
        if recoverable { Standing::Deferred(Cause::Database) } else { Standing::Ended(Ended::Contradicted) }
    };
    report
        .conditions
        .iter()
        .map(|condition| match condition {
            Condition::Unavailable(_) => Standing::Deferred(Cause::Storage),
            Condition::DatabaseFailure { recoverable, .. } | Condition::RegistrationUnresolved { recoverable, .. } => {
                failure(*recoverable)
            }
            Condition::Deferred { never: false, .. } => Standing::Deferred(Cause::Capacity),
            Condition::InProgress { .. } => Standing::Deferred(Cause::Owned),
            Condition::RestorationRefused { .. } => Standing::Deferred(Cause::Refused),
            // What a cleanup could not finish now, a later one finishes.
            Condition::CandidateDue { .. } | Condition::CompensationDue { .. } | Condition::Residue(_) => Standing::Deferred(Cause::Refused),
            Condition::Refused(_)
            | Condition::Unauthorized { .. }
            | Condition::OtherGeneration(_)
            | Condition::Archived
            | Condition::Deferred { never: true, .. } => Standing::Ended(Ended::Unauthorized),
            Condition::UnadoptedDirectory
            | Condition::RegistrationDue(_)
            | Condition::RegistrationRefused { .. }
            | Condition::Uncertain { .. }
            | Condition::Retained { .. }
            | Condition::KeptStage { .. }
            | Condition::PrivateDataMissing
            | Condition::ReconciliationDue(_)
            | Condition::AcceptanceRequired => Standing::Ended(Ended::Decision),
        })
        .max_by_key(|standing| match standing {
            Standing::Ended(Ended::Contradicted) => 9,
            Standing::Deferred(Cause::Storage) => 8,
            Standing::Deferred(Cause::Database) => 7,
            Standing::Deferred(Cause::Refused | Cause::Unexplained | Cause::Unproven) => 5,
            Standing::Deferred(_) => 6,
            Standing::Ended(Ended::Unauthorized) => 2,
            Standing::Ended(Ended::Decision) => 1,
            Standing::Settled => 0,
        })
        .unwrap_or(Standing::Deferred(Cause::Unexplained))
}

/// How an attempt ended: of its project, of each operation it reported, and of
/// those it did not.
#[derive(Debug)]
struct Attempted {
    project: Option<Cause>,
    operations: Vec<(OperationId, Standing)>,
    rest: Cause,
}

/// What the schedule asks of the session. Nothing here waits.
trait Host {
    /// A proof of one project's storage, under way.
    type Proof;

    /// The generation served now, or `None` once the session is ending.
    fn generation(&self) -> Option<String>;
    /// Forgets what is under way for an earlier generation.
    fn reset(&mut self);
    /// Begins reading the page after `after`; whether it was accepted.
    fn survey(&mut self, after: Position) -> bool;
    /// The page asked for with the generation it was read in, `Some(None)` if
    /// it was not read, or `None` while it is under way.
    fn surveyed(&mut self) -> Option<Option<(String, Page)>>;
    fn prove(&mut self, project: i64, standing: &ProjectStanding) -> Option<Self::Proof>;
    fn proven(&mut self, proof: &Self::Proof) -> Option<Result<(), Unproven>>;
    fn enter(&mut self, generation: &str, project: i64, operations: &[OperationId]) -> Result<u64, BackgroundRefused>;
    fn attempted(&mut self, job: u64) -> Option<Attempted>;
    fn tell(&mut self, line: &str);
}

/// An operation attempted before.
struct Known {
    cause: Option<Cause>,
    attempts: u32,
    /// When it is due again; `None` where only a change makes it so.
    due: Option<Instant>,
    /// Its records and project as they were seen after its last attempt.
    seen: Option<u64>,
    /// The last complete look at the records that met it.
    look: u32,
}

/// A project nothing is attempted of until `due`.
struct Held {
    cause: Cause,
    attempts: u32,
    due: Instant,
}

enum Stage<P> {
    Proving(P),
    Proven,
    Entered(u64),
}

struct Lane<P> {
    project: i64,
    operations: Vec<OperationId>,
    stage: Stage<P>,
}

/// When what is attempted, decided from what `host` reports and the time it is
/// given: it does no input or output, and waits for nothing itself.
struct Schedule<H: Host> {
    host: H,
    generation: String,
    known: HashMap<u128, Known>,
    held: HashMap<i64, Held>,
    lanes: Vec<Lane<H::Proof>>,
    /// Read, and not assigned yet.
    rows: VecDeque<Obligation>,
    after: Position,
    looking: bool,
    surveying: bool,
    /// Whether this look read its last page.
    whole: bool,
    look: u32,
    /// The next look begins; earlier than planned once an attempt ended.
    next: Instant,
    /// The earliest pause this look met that has not passed.
    due: Option<Instant>,
    again: bool,
    /// Whether it was said that no further operation is remembered.
    full: bool,
    pause: Duration,
}

fn key(id: &OperationId) -> u128 {
    // An identifier is 128 bits in hexadecimal by construction.
    u128::from_str_radix(id.as_str(), 16).unwrap_or_default()
}

/// What an operation's eligibility depends on beside its attempts.
fn fingerprint(row: &Obligation) -> u64 {
    let mut hasher = DefaultHasher::new();
    (&row.phase, row.round, row.updated_at, &row.standing).hash(&mut hasher);
    hasher.finish()
}

/// Whether the recovery of an operation needs no client.
fn resumable(row: &Obligation) -> bool {
    row.adopted
        || crate::persistence::generated::registers_natively(&row.label)
        || row.label == crate::category::LABEL
        || row.label == crate::category::creation::LABEL
        || row.label == crate::persistence::assets::LABEL
}

enum Eligible {
    Now,
    At(Instant),
    /// Nothing about it is due until it changes.
    Unchanged,
}

impl<H: Host> Schedule<H> {
    fn new(host: H, now: Instant) -> Schedule<H> {
        Schedule {
            host,
            generation: String::new(),
            known: HashMap::new(),
            held: HashMap::new(),
            lanes: Vec::new(),
            rows: VecDeque::new(),
            after: Position::START,
            looking: false,
            surveying: false,
            whole: false,
            look: 0,
            next: now,
            due: None,
            again: false,
            full: false,
            pause: TURN,
        }
    }

    /// Does what can be done now; how long nothing more can, or `None` once
    /// the session is ending.
    fn turn(&mut self, now: Instant) -> Option<Duration> {
        let generation = self.host.generation()?;
        if generation != self.generation {
            self.host.reset();
            self.known.clear();
            self.held.clear();
            self.lanes.clear();
            self.rows.clear();
            (self.looking, self.surveying, self.whole, self.again, self.full) = (false, false, false, false, false);
            self.next = now;
            self.generation = generation;
        }
        let mut moved = self.advance(now);
        moved |= self.discover(now);
        moved |= self.assign(now);
        self.finish_look(now);
        let waiting = self.surveying || !self.lanes.is_empty();
        self.pause = match (moved || self.looking && !waiting, waiting) {
            (true, _) => TURN,
            // Something slow, such as storage that does not return, is not
            // looked at at full pace for ever.
            (false, true) => (self.pause * 2).min(IDLE),
            (false, false) => self.next.saturating_duration_since(now).clamp(TURN, IDLE),
        };
        Some(self.pause)
    }

    /// Takes over what the lanes' proofs and attempts established.
    fn advance(&mut self, now: Instant) -> bool {
        let mut moved = false;
        let mut entered = self.lanes.iter().filter(|lane| matches!(lane.stage, Stage::Entered(_))).count();
        for mut lane in std::mem::take(&mut self.lanes) {
            if let Stage::Proving(proof) = &lane.stage {
                match self.host.proven(proof) {
                    None => {}
                    Some(Ok(())) => {
                        lane.stage = Stage::Proven;
                        moved = true;
                    }
                    Some(Err(unproven)) => {
                        self.hold(lane.project, unproven.into(), now);
                        moved = true;
                        continue;
                    }
                }
            }
            match &lane.stage {
                Stage::Proven if entered < ENTERED => {
                    moved = true;
                    match self.host.enter(&self.generation, lane.project, &lane.operations) {
                        Ok(job) => {
                            lane.stage = Stage::Entered(job);
                            entered += 1;
                        }
                        Err(refused) => {
                            let cause = match refused {
                                BackgroundRefused::Occupied { .. } => Cause::Owned,
                                BackgroundRefused::Capacity => Cause::Capacity,
                                BackgroundRefused::Closed => Cause::Stopped,
                            };
                            self.hold(lane.project, cause, now);
                            continue;
                        }
                    }
                }
                Stage::Entered(job) => {
                    if let Some(attempted) = self.host.attempted(*job) {
                        moved = true;
                        self.attempted(lane.project, lane.operations, attempted, now);
                        continue;
                    }
                }
                _ => {}
            }
            self.lanes.push(lane);
        }
        moved
    }

    fn hold(&mut self, project: i64, cause: Cause, now: Instant) {
        let attempts = self.held.get(&project).filter(|held| held.cause == cause).map_or(0, |held| held.attempts) + 1;
        let due = now + cause.pause(attempts);
        if self.held.len() < REMEMBERED || self.held.contains_key(&project) {
            self.held.insert(project, Held { cause, attempts, due });
        }
        self.wake(due);
        if attempts == 1 && matches!(cause, Cause::Storage | Cause::Unproven) {
            self.host.tell(&format!(
                "project {project}: {}; its recovery is kept and tried again",
                if cause == Cause::Storage { "its storage does not answer" } else { "its directory is not proven its own" }
            ));
        }
    }

    /// Looks again no later than `due`.
    fn wake(&mut self, due: Instant) {
        if self.looking {
            self.due = Some(self.due.map_or(due, |earliest| earliest.min(due)));
        } else {
            self.next = self.next.min(due);
        }
    }

    fn attempted(&mut self, project: i64, operations: Vec<OperationId>, attempted: Attempted, now: Instant) {
        if let Some(cause) = attempted.project {
            self.hold(project, cause, now);
            return;
        }
        self.held.remove(&project);
        let (mut settled, mut deferred, mut ended) = (0, 0, [0; 3]);
        for id in operations {
            let standing = attempted
                .operations
                .iter()
                .find(|(reported, _)| *reported == id)
                .map_or(Standing::Deferred(attempted.rest), |(_, standing)| *standing);
            match self.record(&id, standing, now) {
                Standing::Settled => settled += 1,
                Standing::Deferred(_) => deferred += 1,
                Standing::Ended(why) => ended[why as usize] += 1,
            }
        }
        // More of the project may be waiting behind this batch.
        if self.looking {
            self.again = true;
        } else {
            self.next = now;
        }
        if settled + ended.iter().sum::<usize>() > 0 {
            let [contradicted, unauthorized, decision] = ended;
            self.host.tell(&format!(
                "project {project}: {settled} operation(s) settled, {deferred} tried again later; no further attempt until a change: {decision} await a decision, {unauthorized} are not authorized, {contradicted} are contradicted"
            ));
        }
    }

    /// Remembers what an attempt left of `id`, a cause tried often enough
    /// taken as final.
    fn record(&mut self, id: &OperationId, standing: Standing, now: Instant) -> Standing {
        let look = self.look;
        let earlier = self.known.remove(&key(id));
        let (standing, cause, attempts, due) = match standing {
            Standing::Settled => return standing,
            Standing::Ended(_) => (standing, None, 0, None),
            Standing::Deferred(cause) => {
                let attempts = earlier.filter(|known| known.cause == Some(cause)).map_or(0, |known| known.attempts) + 1;
                if cause.limit().is_some_and(|limit| attempts >= limit) {
                    (Standing::Ended(Ended::Decision), Some(cause), attempts, None)
                } else {
                    (standing, Some(cause), attempts, Some(now + cause.pause(attempts)))
                }
            }
        };
        if let Some(due) = due {
            self.wake(due);
        }
        self.known.insert(key(id), Known { cause, attempts, due, seen: None, look });
        standing
    }

    /// Asks for the next page, or takes over the one asked for.
    fn discover(&mut self, now: Instant) -> bool {
        if self.surveying {
            let Some(page) = self.host.surveyed() else { return false };
            self.surveying = false;
            match page.filter(|(generation, _)| *generation == self.generation) {
                Some((_, page)) => {
                    self.rows = page.obligations.into();
                    match page.next {
                        Some(next) => self.after = next,
                        None => (self.looking, self.whole) = (false, true),
                    }
                }
                // Not read: nothing was concluded, and the look begins again.
                None => {
                    self.looking = false;
                    self.due = Some(now + IDLE);
                }
            }
            return true;
        }
        if !self.rows.is_empty() || !self.looking && now < self.next {
            return false;
        }
        if !self.looking {
            self.looking = true;
            self.after = Position::START;
            self.look = self.look.wrapping_add(1);
            self.due = None;
            self.again = false;
            // Not before this look's own end says so.
            self.next = now + REDISCOVERY;
        }
        self.surveying = self.host.survey(self.after);
        if !self.surveying {
            self.looking = false;
            self.next = now + IDLE;
        }
        self.surveying
    }

    fn eligible(&mut self, row: &Obligation, now: Instant) -> Eligible {
        let print = fingerprint(row);
        // Whatever is under way may still have to be remembered.
        let full = self.known.len() + (LANES + 1) * BATCH > REMEMBERED;
        let known = self.known.get_mut(&key(&row.id));
        let own = match known {
            Some(known) => {
                known.look = self.look;
                match (known.due, known.seen) {
                    (Some(due), _) if due > now => Eligible::At(due),
                    (Some(_), _) => Eligible::Now,
                    (None, None) => {
                        known.seen = Some(print);
                        Eligible::Unchanged
                    }
                    (None, Some(seen)) if seen == print => Eligible::Unchanged,
                    (None, Some(_)) => {
                        (known.cause, known.attempts) = (None, 0);
                        Eligible::Now
                    }
                }
            }
            None if full => {
                if !std::mem::replace(&mut self.full, true) {
                    self.host.tell(&format!("{REMEMBERED} operations are remembered; no other is attempted before one of them settles"));
                }
                Eligible::Unchanged
            }
            None => Eligible::Now,
        };
        let standing = &row.standing;
        if !resumable(row) || standing.archived || standing.directory.is_none() || standing.owner.is_none() {
            return Eligible::Unchanged;
        }
        match (own, self.held.get(&row.project)) {
            (Eligible::Now, Some(held)) if held.due > now => Eligible::At(held.due),
            (own, _) => own,
        }
    }

    /// Gives what was read and is due to free lanes, one per project.
    fn assign(&mut self, now: Instant) -> bool {
        let mut moved = false;
        while let Some(row) = self.rows.pop_front() {
            match self.eligible(&row, now) {
                Eligible::Unchanged => continue,
                Eligible::At(due) => {
                    self.wake_after_look(due);
                    continue;
                }
                Eligible::Now => {}
            }
            // Met again once that attempt has ended.
            if self.lanes.iter().any(|lane| lane.project == row.project) {
                continue;
            }
            if self.lanes.len() >= LANES {
                self.rows.push_front(row);
                break;
            }
            moved = true;
            let mut operations = vec![row.id.clone()];
            while row.adopted
                && operations.len() < BATCH
                && self.rows.front().is_some_and(|next| next.project == row.project && next.adopted)
                && let Some(next) = self.rows.pop_front()
            {
                match self.eligible(&next, now) {
                    Eligible::Now => operations.push(next.id),
                    Eligible::At(due) => self.wake_after_look(due),
                    Eligible::Unchanged => {}
                }
            }
            match self.host.prove(row.project, &row.standing) {
                Some(proof) => self.lanes.push(Lane { project: row.project, operations, stage: Stage::Proving(proof) }),
                None => self.hold(row.project, Cause::Storage, now),
            }
        }
        moved
    }

    /// As [`Schedule::wake`], for a pause met among rows whose look may
    /// already have read its last page.
    fn wake_after_look(&mut self, due: Instant) {
        self.due = Some(self.due.map_or(due, |earliest| earliest.min(due)));
    }

    /// Ends a look whose last page was read and assigned: what it no longer
    /// met is forgotten, and the next look planned.
    fn finish_look(&mut self, now: Instant) {
        if self.looking || self.surveying || !self.rows.is_empty() {
            return;
        }
        if self.again {
            self.again = false;
            self.next = now;
        }
        if let Some(due) = self.due.take() {
            self.next = self.next.min(due.max(now));
        }
        if !std::mem::take(&mut self.whole) {
            return;
        }
        let look = self.look;
        let lanes = &self.lanes;
        self.known
            .retain(|id, known| known.look == look || lanes.iter().any(|lane| lane.operations.iter().any(|held| key(held) == *id)));
        self.held.retain(|project, held| held.due + held.cause.pauses().1 > now || lanes.iter().any(|lane| lane.project == *project));
        self.full = self.full && self.known.len() + (LANES + 1) * BATCH > REMEMBERED;
    }
}

/// The first step of an attempt: it proves the project again, now on a
/// worker and under the generation it was scheduled for, and goes on as the
/// recovery "Check again" hands over to.
struct Resuming {
    composition: Arc<Composition>,
    generation: String,
    project: i64,
    operations: Vec<OperationId>,
}

/// Why an attempt ended before anything of its operations was begun.
struct Unbegun(Option<Cause>);

impl Resuming {
    fn begin(self) -> Result<Box<dyn Continuation>, Unbegun> {
        let Resuming { composition, generation, project: id, operations } = self;
        let database = |_| Unbegun(Some(Cause::Database));
        let store = composition.reader().map_err(|_| Unbegun(Some(Cause::Database)))?;
        if store.generation() != generation {
            return Err(Unbegun(None));
        }
        let standing = store.project_standing(id).map_err(database)?;
        let (mut adopted, mut others) = (Vec::new(), Vec::new());
        for operation in operations {
            let Some(record) = store.operation(&operation).map_err(database)? else { continue };
            if record.phase == Phase::Settled || record.project_id != Some(id) || record.root_label != composition.root_label() {
                continue;
            }
            if record.origin == Origin::Legacy {
                adopted.push(operation);
            } else if super::recovered_by_continuation(&record, &generation) {
                others.push(operation);
            }
        }
        let _ = store.close();
        let (project, owner) = eligible_project(id, standing).ok_or(Unbegun(Some(Cause::Unproven)))?;
        let scope = Arc::new(composition.proven_scope(&project, &owner).map_err(|unproven| Unbegun(Some(unproven.into())))?);
        let nothing = (Vec::new(), Registrations::default());
        if !adopted.is_empty() {
            return Ok(Box::new(Adopting::new(composition, project, scope, (adopted, others), nothing)));
        }
        if others.is_empty() {
            return Err(Unbegun(None));
        }
        Ok(Box::new(Checking::new(composition, project, scope, others, (nothing.0, nothing.1, None))))
    }
}

/// The project a standing lets anything be attempted of, with its directory's
/// owner.
fn eligible_project(id: i64, standing: ProjectStanding) -> Option<(Project, String)> {
    if standing.archived {
        return None;
    }
    Some((Project::recorded(id, standing.directory?).ok()?, standing.owner?))
}

impl Continuation for Resuming {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity { phase: "resume", ..Identity::default() }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        if execution.stop_requested() {
            return Next::Done(Ok(()));
        }
        match self.begin() {
            Ok(next) => Next::Await(next, Wait::Yield),
            Err(unbegun) => {
                execution.retain(Arc::new(unbegun));
                Next::Done(Ok(()))
            }
        }
    }
}

impl From<Unproven> for Cause {
    fn from(unproven: Unproven) -> Cause {
        match unproven {
            Unproven::Storage => Cause::Storage,
            Unproven::Authority => Cause::Unproven,
        }
    }
}

type Shared<T> = Arc<Mutex<Option<T>>>;

fn taken<T>(shared: &Shared<T>) -> Option<T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn put<T>(shared: &Shared<T>, value: T) {
    *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
}

/// The session as the schedule's [`Host`].
struct Session {
    /// Never kept alive: the composition's release requires it alone.
    engine: Weak<Engine>,
    reads: Arc<Reads>,
    composition: Arc<Composition>,
    survey: Option<(u64, Shared<(String, Page)>)>,
    /// Proofs whose thread has not returned, of whatever generation.
    proving: Arc<AtomicUsize>,
}

/// What it asked to read is not kept for nobody.
impl Drop for Session {
    fn drop(&mut self) {
        self.reset();
    }
}

/// One fewer proof under way, however its thread ended.
struct Proving(Arc<AtomicUsize>);

impl Drop for Proving {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Host for Session {
    type Proof = Shared<Result<(), Unproven>>;

    fn generation(&self) -> Option<String> {
        let engine = self.engine.upgrade()?;
        engine.retirement().is_none().then(|| self.composition.generation())
    }

    fn reset(&mut self) {
        if let Some((read, _)) = self.survey.take() {
            let _ = self.reads.release(read);
        }
    }

    fn survey(&mut self, after: Position) -> bool {
        // Leaves most of the service to its clients, so none of them is
        // refused for a page nobody waits for.
        let crowded = self.engine.upgrade().is_none_or(|engine| {
            let ledger = engine.resources();
            2 * (ledger.in_use(Resource::Reads).count + 1) > ledger.capacities().get(Resource::Reads).total.count
        });
        if crowded {
            return false;
        }
        let page: Shared<(String, Page)> = Shared::default();
        let (result, root) = (Arc::clone(&page), self.composition.root_label().to_owned());
        let read = Box::new(move |store: &crate::persistence::Store| {
            let read = store.obligations(&root, after, PAGE).map_err(|e| (super::job::READ_FAILED, e.to_string()))?;
            put(&result, (store.generation().to_owned(), read));
            Ok(Value::Null)
        });
        match self.reads.submit(super::job::READ_FAILED, read) {
            Ok(read) => {
                self.survey = Some((read, page));
                true
            }
            Err(_) => false,
        }
    }

    fn surveyed(&mut self) -> Option<Option<(String, Page)>> {
        let Some((read, page)) = &self.survey else { return Some(None) };
        let pending = self.reads.query_with(*read, |viewed| matches!(viewed, crate::reads::Viewed::Pending));
        if pending == Ok(true) {
            return None;
        }
        let page = taken(page);
        self.reset();
        Some(page)
    }

    fn prove(&mut self, project: i64, standing: &ProjectStanding) -> Option<Self::Proof> {
        let proof: Self::Proof = Shared::default();
        let Some((project, owner)) = eligible_project(project, standing.clone()) else {
            put(&proof, Err(Unproven::Authority));
            return Some(proof);
        };
        if self.proving.load(Ordering::Acquire) >= LANES {
            return None;
        }
        self.proving.fetch_add(1, Ordering::AcqRel);
        let under_way = Proving(Arc::clone(&self.proving));
        let (result, composition) = (Arc::clone(&proof), Arc::clone(&self.composition));
        // Detached: storage may never return. It holds nothing the session's
        // end waits for.
        thread::Builder::new()
            .name("creatorcrate-storage-proof".to_owned())
            .spawn(move || {
                let proven = composition.proven_scope(&project, &owner).map(drop);
                put(&result, proven);
                drop(under_way);
            })
            .ok()?;
        Some(proof)
    }

    fn proven(&mut self, proof: &Self::Proof) -> Option<Result<(), Unproven>> {
        taken(proof)
    }

    fn enter(&mut self, generation: &str, project: i64, operations: &[OperationId]) -> Result<u64, BackgroundRefused> {
        let engine = self.engine.upgrade().ok_or(BackgroundRefused::Closed)?;
        let resuming = Box::new(Resuming {
            composition: Arc::clone(&self.composition),
            generation: generation.to_owned(),
            project,
            operations: operations.to_vec(),
        });
        let enter = || engine.enter_background(&project.to_string(), resuming);
        match self.composition.restoration() {
            Some(restoration) => restoration.while_idle(enter).unwrap_or(Err(BackgroundRefused::Closed)),
            None => enter(),
        }
    }

    fn attempted(&mut self, job: u64) -> Option<Attempted> {
        let rest = |rest| Some(Attempted { project: None, operations: Vec::new(), rest });
        let Some(Ok(snapshot)) = self.engine.upgrade().map(|engine| engine.status(job)) else {
            return rest(Cause::Unexplained);
        };
        let unreported = match snapshot.state {
            JobState::Queued | JobState::Running => return None,
            JobState::Cancelled => Cause::Stopped,
            JobState::Succeeded | JobState::Failed(_) => Cause::Unexplained,
        };
        let retained = snapshot.result.as_ref().map(|retained| &retained.0);
        if let Some(Unbegun(project)) = retained.and_then(|retained| retained.downcast_ref()) {
            return Some(Attempted { project: *project, operations: Vec::new(), rest: Cause::Unexplained });
        }
        let Some(Outcome::Checked { reports, .. }) = retained.and_then(|retained| retained.downcast_ref()) else {
            return rest(unreported);
        };
        let operations = reports
            .iter()
            .map(|report| {
                let standing = match standing(report) {
                    Standing::Settled => Standing::Settled,
                    // Cut short, an operation says nothing final about itself.
                    _ if unreported == Cause::Stopped => Standing::Deferred(Cause::Stopped),
                    standing => standing,
                };
                (report.operation_id.clone(), standing)
            })
            .collect();
        Some(Attempted { project: None, operations, rest: unreported })
    }

    fn tell(&mut self, line: &str) {
        use std::io::Write as _;
        let _ = writeln!(io::stderr(), "creatorcrate-native-worker: automatic recovery: {line}");
    }
}

/// A running schedule of one session, on a thread of its own that holds no
/// database connection, storage or engine: this one, or another that likewise
/// only enters background jobs (`crate::ownership::background`).
pub(crate) struct Automatic {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Automatic {
    pub(crate) fn start(engine: &Arc<Engine>, reads: Arc<Reads>, composition: Arc<Composition>) -> io::Result<Automatic> {
        let covers = composition.covers().map(Arc::clone);
        let session = Session {
            engine: Arc::downgrade(engine),
            reads,
            composition,
            survey: None,
            proving: Arc::default(),
        };
        let mut schedule = Schedule::new(session, Instant::now());
        Automatic::turning("creatorcrate-recovery", None, move |now| {
            if let Some(covers) = &covers {
                covers.expire(now);
            }
            schedule.turn(now)
        })
    }

    /// Runs `turn` on a thread named `name`, again and again after the pause it
    /// tells, until it tells none or the schedule is ended.
    pub(crate) fn turning(
        name: &str,
        stack: Option<usize>,
        mut turn: impl FnMut(Instant) -> Option<Duration> + Send + 'static,
    ) -> io::Result<Automatic> {
        let stop: Arc<(Mutex<bool>, Condvar)> = Arc::default();
        let observed = Arc::clone(&stop);
        let mut builder = thread::Builder::new().name(name.to_owned());
        if let Some(bytes) = stack {
            builder = builder.stack_size(bytes);
        }
        let thread = builder.spawn(move || {
            let (stopped, changed) = &*observed;
            while let Some(pause) = turn(Instant::now()) {
                let stopped = stopped.lock().unwrap_or_else(PoisonError::into_inner);
                let (stopped, _) = changed
                    .wait_timeout_while(stopped, pause, |stopped| !*stopped)
                    .unwrap_or_else(PoisonError::into_inner);
                if *stopped {
                    break;
                }
            }
        })?;
        Ok(Automatic { stop, thread: Some(thread) })
    }

    /// Ends the schedule: nothing more is entered once this returns `true`,
    /// which it does unless the thread has not ended by `deadline`. It waits
    /// for nothing of the session, so that is a matter of one turn.
    pub(crate) fn end_by(&mut self, deadline: Instant) -> bool {
        let (stopped, changed) = &*self.stop;
        *stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        changed.notify_all();
        while self.thread.as_ref().is_some_and(|thread| !thread.is_finished()) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if let Some(thread) = self.thread.take() {
            // A schedule that failed entered nothing more either.
            let _ = thread.join();
        }
        true
    }
}

#[cfg(test)]
#[path = "automatic_tests.rs"]
pub(crate) mod tests;
