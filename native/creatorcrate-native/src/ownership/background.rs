//! What the serving session carries out by itself, with no client, browser or
//! request, on the model of the automatic recovery (`recovery::automatic`): the
//! adoption and cleanup of project directories, and the scan of the global
//! Watermarks (`crate::watermark::scan`).
//!
//! **A run** is one background job (`crate::jobs`, "Background entry"): it
//! passes no queue, holds no project's grant and never makes a client's work
//! wait. It goes from project to project, one at a time ([`Running`]): it reads
//! the records in a snapshot of its own, looks at storage with no database
//! connection open, and has the session's write owner record what it
//! established in one short transaction, giving up its worker in between. Each
//! lifecycle first goes once over the projects there were when it began and
//! later only looks again at those it could not look at. What a run is done
//! with is recorded, so the next one goes on from there.
//!
//! **Before adoption** each of its runs resolves what an interruption left of a
//! project's creation, relocation or deletion (`crate::projects::recovery`), so
//! that every project's directory is where its record says before any is looked
//! at.
//!
//! **The Watermark scan** has the one run only while neither lifecycle is due: it
//! is asked to stop as soon as one is, and begins again after it. Nothing of a
//! scan is recorded before all of it is, so it leaves nothing behind.
//!
//! **Bounds.** At most [`OCCUPIED`] run at a time, of everything together:
//! with what the automatic recovery attempts at once that is still fewer than
//! the engine's workers, so that storage that never answers takes at most one
//! of them. What the schedule remembers is one value of fixed size
//! ([`Schedule`], [`STATE_BYTES`]): which projects are left is the database's to
//! tell, never this process's to remember. A run's memory is reserved when it
//! begins ([`RUN_BYTES`]) and never waited for.
//!
//! **Lifetime.** One database generation at a time: a schedule and a run belong
//! to the generation they began in, which every read and every transaction
//! confirms. While a Restore is prepared, installed or not adopted yet nothing
//! is entered, and one under way is asked to stop, which it does between two
//! projects or two files. When another database is served everything begins
//! afresh from its own records. Retirement ends the schedule; a run under way settles as every other
//! job does.
//!
//! **Readiness.** Until adoption has gone over every project there was, the
//! application's own scans are told that none is ready
//! (`Store::browse_scanned_projects`). That is read from the record of the
//! database that is served, so it holds for exactly that one.

use std::io;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::adoption::{self, Binding, Decided, Stepped};
use super::cleanup::{self, Recorded};
use super::reason;
use crate::jobs::{
    Authority, BackgroundRefused, Class, Completion, Continuation, Decision, Engine, Execution, Identity, JobState, Need, Next, Reservation, Resource,
    Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::ownership::{Cleaned, FACTS_BYTES, FACTS_CATEGORIES, Lifecycle, Outcome, Pending, RETRYABLE, Sweep, Unresolved};
use crate::persistence::projects::Interrupted;
use crate::persistence::records::Write;
use crate::persistence::{Failure, PersistenceError, Store};
use crate::projects::Whole;
use crate::projects::recovery::{Resolved, resolve};
use crate::recovery::automatic::Automatic;
use crate::recovery::job::Composition;
use crate::watermark::scan::{self, Origin, Scanning};

/// Runs under way at once.
const OCCUPIED: usize = 1;
/// The engine's workers (`jobs::Limits::production`): the session's own work
/// always leaves at least one of them.
const WORKERS: usize = 4;
const _: () = assert!(crate::recovery::automatic::ENTERED + OCCUPIED < WORKERS);
/// The engine label of a run. It is no project's, and a run holds no grant.
const LABEL: &str = "project-ownership";
/// What a run holds at its largest: a manifest and once more as text with
/// every byte replaced, or once more as it is read again, with what checking it
/// takes, and twice what a project records.
const RUN_BYTES: u64 =
    (5 * super::manifest::LIMIT + 2 * (2 * FACTS_BYTES + FACTS_CATEGORIES * size_of::<crate::persistence::ownership::Category>()) + 256 * 1024) as u64;
/// Projects to look at again that are read at once.
const PAGE: usize = 64;
/// How often a project whose state changes while it is looked at is decided
/// afresh before it is left for later.
const ATTEMPTS: u8 = 3;

/// The pause before projects are looked at again, doubled each time and capped.
const AGAIN: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(30 * 60));
/// Likewise after a run failed.
const FAILED: (Duration, Duration) = (Duration::from_millis(250), Duration::from_secs(30 * 60));
/// Before a run that was not entered is tried again.
const SOON: Duration = Duration::from_millis(250);
/// Likewise one that was stopped, or found no memory left for it.
const STOPPED: (Duration, Duration) = (SOON, Duration::from_secs(30));
/// Before cleanup asks again whether adoption has gone over every project.
const DEFERRED: Duration = Duration::from_secs(5);
/// The shortest and the longest pause of the schedule; the longest bounds how
/// late it sees another generation or the end of its session.
const TURN: Duration = Duration::from_millis(20);
const IDLE: Duration = Duration::from_secs(1);
/// The stack of the schedule's one thread.
const STACK_BYTES: usize = 256 * 1024;

/// Before the Watermarks are scanned again where the deployment asks for no
/// repetition: longer than a session lasts.
const NEVER: Duration = Duration::from_secs(10 * 366 * 24 * 60 * 60);

/// What is run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Ownership(Lifecycle),
    Watermarks,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ran {
    /// Whether projects are left to look at again.
    Whole { again: bool },
    /// Cleanup: adoption has not gone over every project yet.
    Deferred,
    Stopped,
    Failed,
}

/// What a run has the write owner do.
enum Command {
    /// What became of an interrupted operation, which is owned until then.
    Resolved(Box<Interrupted>, Resolved, Authority),
    Begin,
    Keep(Binding),
    Adopted(Outcome, Option<String>),
    Cleaned(Cleaned),
    End,
}

/// Which projects a run looks at next.
enum Going {
    /// Every one, in one pass.
    Over,
    /// Those that are left to look at again, a page at a time.
    Again { page: Box<[i64; PAGE]>, count: usize, at: usize },
}

/// One run of a lifecycle.
struct Running {
    composition: Arc<Composition>,
    generation: Arc<str>,
    of: Lifecycle,
    /// Whether it is the first of its lifecycle in this generation.
    first: bool,
    going: Option<Going>,
    /// The record after which interrupted operations are looked for, until none
    /// is left.
    interrupted: Option<i64>,
    /// The project being looked at, and where the run has come to it from.
    project: i64,
    attempts: u8,
    command: Option<Command>,
    /// Held for its release alone.
    held: Option<Reservation>,
}

/// Whether `error` is of what the database holds of one project, rather than of
/// the database.
fn of_the_record(error: &PersistenceError) -> bool {
    error.class() == Failure::Persistent
}

/// What a run does next.
enum Onward {
    Write(Command),
    /// The next project.
    Next,
    End(Ran),
}

impl Running {
    fn read<T>(&self, body: impl FnOnce(&Store) -> Result<T, PersistenceError>) -> Result<T, PersistenceError> {
        let store = self.composition.reader().map_err(PersistenceError::Conflict)?;
        if store.generation() != &*self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let read = store.read(body)?;
        store.close()?;
        read
    }

    fn sweep(&self) -> Sweep {
        if matches!(self.going, Some(Going::Over)) { Sweep::Pass } else { Sweep::Revisit }
    }

    /// Whether there is anything `of` looks at again by itself.
    fn left(&self) -> Result<bool, PersistenceError> {
        let of = self.of;
        self.read(|store| {
            let interrupted = of == Lifecycle::Adoption && !store.interrupted_projects(0, 1, false)?.is_empty();
            Ok(interrupted || store.revisited_projects(of, 0, &mut [0])? > 0)
        })
    }

    /// Resolves the next interrupted operation, none once there is no other.
    fn resolve(&mut self, execution: &Execution<'_>) -> Result<Option<Onward>, PersistenceError> {
        while let Some(after) = self.interrupted {
            let suspended = self.first;
            let Some((at, found)) = self.read(|store| store.interrupted_projects(after, 1, suspended))?.pop() else {
                self.interrupted = None;
                break;
            };
            self.interrupted = Some(at);
            let Some(Interrupted { id, .. }) = found else { continue };
            // One that is owned is under way. Its record is read again once it
            // is this run's: it may just have ended.
            let Ok(owned) = execution.own(&self.generation, id.as_str()) else { continue };
            let authority = owned.into_authority();
            let again = self.read(|store| store.interrupted_projects(at - 1, 1, suspended))?.pop();
            let Some((_, Some(interrupted))) = again.filter(|(again, _)| *again == at) else { continue };
            let directory = interrupted.from.as_ref().unwrap_or(&interrupted.to);
            if !Whole::engage(execution, &self.composition, interrupted.project, directory) {
                continue;
            }
            let resolved = resolve(self.composition.projects(), &interrupted, &|| execution.stop_requested());
            execution.release_footprint();
            if resolved != Resolved::Later {
                return Ok(Some(Onward::Write(Command::Resolved(Box::new(interrupted), resolved, authority))));
            }
        }
        Ok(None)
    }

    /// Begins, or goes on to the next project, once nothing interrupted is left
    /// to resolve.
    fn proceed(&mut self, execution: &Execution<'_>) -> Result<Onward, PersistenceError> {
        if let Some(onward) = self.resolve(execution)? {
            return Ok(onward);
        }
        Ok(if std::mem::take(&mut self.first) { Onward::Write(Command::Begin) } else { Onward::Next })
    }

    /// Finds the next project and looks at it.
    fn next(&mut self, execution: &Execution<'_>) -> Result<Onward, PersistenceError> {
        let of = self.of;
        // The pass and its next project, in one snapshot.
        let (running, following, adopted) = self.read(|store| {
            let running = store.ownership_progress(of)?.filter(|progress| progress.running);
            let following = running.map(|progress| store.next_project(progress.cursor, progress.upper)).transpose()?;
            Ok((running.is_some(), following.flatten(), store.ownership_adopted()?))
        })?;
        if of == Lifecycle::Cleanup && !adopted {
            return Ok(Onward::End(Ran::Deferred));
        }
        let mut going = self.going.take().unwrap_or_else(|| match running {
            true => Going::Over,
            false => Going::Again { page: Box::new([0; PAGE]), count: 0, at: 0 },
        });
        let next = match &mut going {
            Going::Over if running && following.is_none() => return Ok(Onward::Write(Command::End)),
            // None as well where its record was ended meanwhile.
            Going::Over => following,
            Going::Again { page, count, at } => {
                if at == count {
                    let after = self.project;
                    (*count, *at) = (self.read(|store| store.revisited_projects(of, after, &mut page[..]))?, 0);
                }
                page[..*count].get(*at).copied().inspect(|_| *at += 1)
            }
        };
        self.going = Some(going);
        let Some(project) = next else { return Ok(Onward::End(Ran::Whole { again: self.left()? })) };
        (self.project, self.attempts) = (project, 0);
        self.look(execution)
    }

    fn look(&mut self, execution: &Execution<'_>) -> Result<Onward, PersistenceError> {
        match self.of {
            Lifecycle::Adoption => self.adopt(),
            Lifecycle::Cleanup => self.clean(execution),
        }
    }

    /// Decides what the project needs, as often as its state changes meanwhile.
    fn adopt(&mut self) -> Result<Onward, PersistenceError> {
        let settle = |outcome, bind| Ok(Onward::Write(Command::Adopted(outcome, bind)));
        while self.attempts < ATTEMPTS {
            self.attempts += 1;
            let project = self.project;
            let subject = match self.read(|store| store.ownership_subject(project)) {
                Ok(Some(subject)) => subject,
                // Gone: nothing is left to record of it.
                Ok(None) => return settle(Outcome::NotRequired, None),
                Err(error) if of_the_record(&error) => return settle(Outcome::Retryable(reason::INSPECTION_FAILED), None),
                Err(error) => return Err(error),
            };
            match adoption::decide(self.composition.projects(), &subject) {
                Decided::Settle(outcome, bind) => return settle(outcome, bind),
                Decided::Keep(binding) => return Ok(Onward::Write(Command::Keep(binding))),
                Decided::Publish(binding) => {
                    if let Stepped::Settle(outcome, bind) = binding.publish(self.composition.projects()) {
                        return settle(outcome, bind);
                    }
                }
            }
        }
        settle(Outcome::Retryable(reason::STATE_CHANGED), None)
    }

    fn clean(&mut self, execution: &Execution<'_>) -> Result<Onward, PersistenceError> {
        let project = self.project;
        let left = |reason| Cleaned { unresolved: Some(Unresolved::new(RETRYABLE, reason)), ..Cleaned::default() };
        // A job that has the project may be changing its files.
        if execution.granted(&project.to_string()) {
            return Ok(Onward::Write(Command::Cleaned(left("project-busy"))));
        }
        let mut read = || {
            self.read(|store| {
                let (subject, facts) = (store.ownership_subject(project)?, store.manifest_facts(project)?);
                Ok(subject.zip(facts).map(|(subject, facts)| Recorded { subject, facts }))
            })
        };
        // Nothing moves or deletes the directory while a file of it is judged
        // for the last time and removed. The claim is given up between two.
        let claims = cleanup::Claims {
            take: &|directory| Whole::engage(execution, &self.composition, project, directory),
            give_up: &|| execution.release_footprint(),
        };
        let cleaned = match read() {
            Ok(Some(recorded)) => cleanup::clean(self.composition.projects(), &recorded, &mut read, &claims),
            Ok(None) => Ok(Cleaned::default()),
            Err(error) => Err(error),
        };
        match cleaned {
            Ok(cleaned) => Ok(Onward::Write(Command::Cleaned(cleaned))),
            Err(error) if of_the_record(&error) => Ok(Onward::Write(Command::Cleaned(left(reason::INSPECTION_FAILED)))),
            Err(error) => Err(error),
        }
    }

    /// Goes on from what the write owner committed.
    fn committed(&mut self, execution: &Execution<'_>, command: Command, decision: Decision) -> Result<Onward, PersistenceError> {
        let settle = |outcome, bind| Ok(Onward::Write(Command::Adopted(outcome, bind)));
        match command {
            Command::Resolved(.., authority) => {
                drop(authority);
                self.proceed(execution)
            }
            Command::Begin | Command::Cleaned(_) => Ok(Onward::Next),
            Command::End => Ok(Onward::End(Ran::Whole { again: self.left()? })),
            Command::Adopted(..) => match decision.take::<bool>() {
                Some(true) => Ok(Onward::Next),
                _ => self.adopt(),
            },
            Command::Keep(binding) => match decision.take::<Pending>() {
                Some(Pending::Kept) => match binding.publish(self.composition.projects()) {
                    Stepped::Settle(outcome, bind) => settle(outcome, bind),
                    Stepped::Again => self.adopt(),
                },
                Some(Pending::Taken) => settle(binding.taken(), None),
                _ => self.adopt(),
            },
        }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, ran: Ran) -> Next {
        execution.retain(Arc::new(ran));
        Next::Done(Ok(()))
    }

    fn go(mut self: Box<Self>, execution: &Execution<'_>, onward: Result<Onward, PersistenceError>) -> Next {
        match onward {
            Ok(Onward::Write(command)) => {
                self.command = Some(command);
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] })
            }
            Ok(Onward::Next) => Next::Await(self, Wait::Yield),
            Ok(Onward::End(ran)) => self.end(execution, ran),
            Err(_) => self.end(execution, Ran::Failed),
        }
    }
}

impl Continuation for Running {
    fn kind(&self) -> &'static str {
        "project_ownership"
    }

    fn identity(&self) -> Identity {
        let phase = match self.of {
            Lifecycle::Adoption => "adopt",
            Lifecycle::Cleanup => "clean",
        };
        Identity { generation: Some(Arc::clone(&self.generation)), operation: None, phase, item: self.project.try_into().ok() }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        // Between two projects, and never with a marker written and not yet
        // recorded unless its transaction did not commit.
        if execution.stop_requested() && !matches!(completion, Completion::Written(_) | Completion::Reserved(_)) {
            return self.end(execution, Ran::Stopped);
        }
        match completion {
            Completion::Started => match execution.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, RUN_BYTES))]) {
                Ok(held) => {
                    self.held = Some(held);
                    let onward = self.proceed(execution);
                    self.go(execution, onward)
                }
                Err(_) => self.end(execution, Ran::Stopped),
            },
            Completion::Resumed => {
                let onward = self.next(execution);
                self.go(execution, onward)
            }
            Completion::Reserved(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            Completion::Written(Written { outcome, reservation, .. }) => {
                drop(reservation);
                let (WriteOutcome::Committed(decision), Some(command)) = (outcome, self.command.take()) else {
                    return self.end(execution, if execution.stop_requested() { Ran::Stopped } else { Ran::Failed });
                };
                let onward = self.committed(execution, command, decision);
                self.go(execution, onward)
            }
            Completion::Stopped | Completion::Retired => self.end(execution, Ran::Stopped),
            _ => self.end(execution, Ran::Failed),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match &self.command {
            Some(Command::Resolved(interrupted, resolved, _)) => w.settle_interrupted(interrupted, *resolved).map(Decision::new),
            Some(Command::Begin) => w.begin_ownership().map(Decision::new),
            Some(Command::Keep(binding)) => w.keep_pending(self.project, &binding.token).map(Decision::new),
            Some(Command::Adopted(outcome, bind)) => w.settle_adoption(self.sweep(), self.project, bind.as_deref(), *outcome).map(Decision::new),
            Some(Command::Cleaned(cleaned)) => w.settle_cleanup(self.sweep(), self.project, cleaned).map(Decision::new),
            Some(Command::End) => w.end_ownership_pass(self.of).map(Decision::new),
            None => Err(PersistenceError::Conflict("the run has nothing to record".to_owned())),
        }
    }

    /// The pass recognizes a project it is already past, and a token its own.
    /// Outside of it the same thing would be counted and logged twice.
    fn retries_uncertain(&self) -> bool {
        self.sweep() == Sweep::Pass || matches!(self.command, Some(Command::Resolved(..) | Command::Begin | Command::Keep(_) | Command::End))
    }
}

/// What the schedule asks of the session. Nothing here waits.
trait Host {
    /// The generation served now, or `None` once the session is ending.
    fn generation(&self) -> Option<String>;
    /// Begins `work`, which was `due`.
    fn enter(&mut self, generation: &str, work: Work, due: Due) -> Result<u64, BackgroundRefused>;
    /// Asks the run `job` to stop where it can.
    fn stop(&mut self, job: u64);
    /// How long after a scan of the Watermarks the next is due.
    fn interval(&self) -> Duration;
    /// How the run `job` ended, or `None` while it is under way.
    fn ended(&mut self, job: u64) -> Option<Ran>;
    fn tell(&mut self, line: &str);
}

/// When something runs next.
#[derive(Clone, Copy, Debug)]
struct Due {
    at: Instant,
    /// Runs in a row that left projects to look at again, that failed and that
    /// were stopped.
    again: u32,
    failed: u32,
    stopped: u32,
    first: bool,
}

impl Due {
    fn new(at: Instant) -> Due {
        Due { at, again: 0, failed: 0, stopped: 0, first: true }
    }

    fn after(&mut self, ran: Ran, now: Instant) {
        let pause = |(first, longest): (Duration, Duration), before: u32| first.saturating_mul(1 << before.min(16)).min(longest);
        let wait = match ran {
            Ran::Whole { again } => {
                (self.failed, self.stopped, self.first) = (0, 0, false);
                // With nothing left it only asks the database, now and then,
                // whether that still holds.
                let wait = if again { pause(AGAIN, self.again) } else { AGAIN.1 };
                self.again = if again { self.again + 1 } else { 0 };
                wait
            }
            Ran::Deferred => {
                (self.failed, self.stopped, self.first) = (0, 0, false);
                DEFERRED
            }
            Ran::Stopped => {
                let wait = pause(STOPPED, self.stopped);
                self.stopped += 1;
                wait
            }
            Ran::Failed => {
                let wait = pause(FAILED, self.failed);
                self.failed += 1;
                wait
            }
        };
        self.at = now + wait;
    }
}

/// When what is run, decided from what `host` reports and the time it is
/// given. It has a fixed size whatever there is to do.
struct Schedule<H: Host> {
    host: H,
    generation: String,
    under_way: Option<(Work, u64)>,
    adoption: Due,
    cleanup: Due,
    watermarks: Due,
    pause: Duration,
}

/// What the schedule remembers, with the text of a generation: compiled in, and
/// beside the engine's ledger (provisional, RS-01).
const STATE_BYTES: usize = size_of::<Schedule<Session>>() + 32;
const _: () = assert!(STATE_BYTES <= 256);
/// With the stack of its thread: all this module ever holds beside the ledger.
const OUTSIDE_LEDGER_BYTES: usize = STATE_BYTES + STACK_BYTES;
const _: () = assert!(OUTSIDE_LEDGER_BYTES <= 256 * 1024 + 256);

impl<H: Host> Schedule<H> {
    fn new(host: H, now: Instant) -> Schedule<H> {
        let due = Due::new(now);
        Schedule { host, generation: String::new(), under_way: None, adoption: due, cleanup: due, watermarks: due, pause: TURN }
    }

    /// Does what can be done now; how long nothing more can, or `None` once the
    /// session is ending.
    fn turn(&mut self, now: Instant) -> Option<Duration> {
        let generation = self.host.generation()?;
        if generation != self.generation {
            // A run of the earlier one ends by itself: it reads and writes in
            // no other.
            (self.generation, self.under_way) = (generation, None);
            (self.adoption, self.cleanup, self.watermarks) = (Due::new(now), Due::new(now), Due::new(now));
        }
        if let Some((work, job)) = self.under_way {
            let Some(ran) = self.host.ended(job) else {
                if work == Work::Watermarks && self.adoption.at.min(self.cleanup.at) <= now {
                    self.host.stop(job);
                    self.pause = TURN;
                    return Some(TURN);
                }
                self.pause = (self.pause * 2).min(IDLE);
                return Some(self.pause);
            };
            self.under_way = None;
            self.ended(work, ran, now);
        }
        for work in [Work::Ownership(Lifecycle::Adoption), Work::Ownership(Lifecycle::Cleanup), Work::Watermarks] {
            let due = *self.due(work);
            if due.at > now {
                continue;
            }
            match self.host.enter(&self.generation, work, due) {
                Ok(job) => {
                    self.under_way = Some((work, job));
                    self.pause = TURN;
                    return Some(TURN);
                }
                Err(_) => self.due(work).at = now + SOON,
            }
        }
        self.pause = TURN;
        let next = self.adoption.at.min(self.cleanup.at).min(self.watermarks.at);
        Some(next.saturating_duration_since(now).clamp(TURN, IDLE))
    }

    fn due(&mut self, work: Work) -> &mut Due {
        match work {
            Work::Ownership(Lifecycle::Adoption) => &mut self.adoption,
            Work::Ownership(Lifecycle::Cleanup) => &mut self.cleanup,
            Work::Watermarks => &mut self.watermarks,
        }
    }

    fn ended(&mut self, work: Work, ran: Ran, now: Instant) {
        let due = self.due(work);
        due.after(ran, now);
        // Said once for each time it goes wrong.
        let told = ran == Ran::Failed && due.failed == 1;
        if work == Work::Watermarks && matches!(ran, Ran::Whole { .. }) {
            self.watermarks.at = now + self.host.interval();
        }
        if told {
            self.host.tell(match work {
                Work::Ownership(Lifecycle::Adoption) => {
                    "the adoption of project directories paused: the database could not be read or written; it is tried again"
                }
                Work::Ownership(Lifecycle::Cleanup) => {
                    "the cleanup of legacy manifests paused: the database could not be read or written; it is tried again"
                }
                Work::Watermarks => {
                    "the global Watermark scan failed: their directory or the database could not be read or written; it is tried again"
                }
            });
        }
    }
}

/// The session as the schedule's [`Host`].
struct Session {
    /// Never kept alive: the composition's release requires it alone.
    engine: Weak<Engine>,
    composition: Arc<Composition>,
}

impl Host for Session {
    fn generation(&self) -> Option<String> {
        let engine = self.engine.upgrade()?;
        engine.retirement().is_none().then(|| self.composition.generation())
    }

    fn enter(&mut self, generation: &str, work: Work, Due { first, failed, .. }: Due) -> Result<u64, BackgroundRefused> {
        let engine = self.engine.upgrade().ok_or(BackgroundRefused::Closed)?;
        let (label, run): (_, Box<dyn Continuation>) = match work {
            Work::Ownership(of) => (
                LABEL,
                Box::new(Running {
                    composition: Arc::clone(&self.composition),
                    generation: generation.into(),
                    of,
                    first,
                    going: None,
                    interrupted: (of == Lifecycle::Adoption).then_some(0),
                    project: 0,
                    attempts: 0,
                    command: None,
                    held: None,
                }),
            ),
            Work::Watermarks => {
                let origin = Origin::Session { first, failed: failed > 0 };
                (scan::KIND, Box::new(Scanning::new(Arc::clone(&self.composition), generation.into(), origin)))
            }
        };
        let enter = || engine.enter_background(label, run);
        match self.composition.restoration() {
            Some(restoration) => restoration.while_idle(enter).unwrap_or(Err(BackgroundRefused::Closed)),
            None => enter(),
        }
    }

    fn stop(&mut self, job: u64) {
        if let Some(engine) = self.engine.upgrade() {
            let _ = engine.cancel(job);
        }
    }

    fn interval(&self) -> Duration {
        self.composition.watermark_interval().unwrap_or(NEVER)
    }

    fn ended(&mut self, job: u64) -> Option<Ran> {
        let Some(Ok(snapshot)) = self.engine.upgrade().map(|engine| engine.status(job)) else { return Some(Ran::Failed) };
        match snapshot.state {
            JobState::Queued | JobState::Running => None,
            JobState::Cancelled => Some(Ran::Stopped),
            JobState::Succeeded | JobState::Failed(_) => {
                Some(snapshot.result.and_then(|retained| retained.0.downcast_ref().copied()).unwrap_or(Ran::Failed))
            }
        }
    }

    fn tell(&mut self, line: &str) {
        use io::Write as _;
        let _ = writeln!(io::stderr(), "creatorcrate-native-worker: {line}");
    }
}

/// Starts all of it for the session of `engine`, on one thread of its
/// own that holds no database connection, storage or engine.
pub(crate) fn start(engine: &Arc<Engine>, composition: Arc<Composition>) -> io::Result<Automatic> {
    let mut schedule = Schedule::new(Session { engine: Arc::downgrade(engine), composition }, Instant::now());
    Automatic::turning("creatorcrate-ownership", Some(STACK_BYTES), move |now| schedule.turn(now))
}

#[cfg(test)]
pub(crate) mod tests;
