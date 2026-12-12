//! The resumable durable operation on the permanent engine: real SQLite
//! transactions through the session's write owner and real filesystem
//! effects through the shared ordered movement, two members in one call.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rusqlite::Connection;

use super::*;
use crate::durable::{OperationSpec, Scope, prepare_unsupervised};
use crate::filesystem::workspace::tests::Scratch;
use crate::filesystem::workspace::WorkspaceArea;
use crate::jobs::resources::{Capacities, Capacity};
use crate::jobs::{
    AdmissionError, Class, Completion, Continuation, Engine, Execution, Identity,
    JobState, Limits, Next, Reservation, Wait, Work, WriteOutcome, Written,
};
use crate::persistence::{Failure, Store};
use crate::persistence::tests::{GENERATION, database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const WAIT: Duration = Duration::from_secs(10);
const ROTATED: &str = "fedcba9876543210fedcba9876543210";

struct Fixture {
    _scratch: Scratch,
    db: PathBuf,
    root_path: PathBuf,
    native_path: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let db = database(&scratch, "app.db", Some(EFFECTS_SQL));
        let root_path = scratch.subdir("root");
        let native_path = scratch.subdir("native");
        std::fs::write(root_path.join("a.txt"), "first").unwrap();
        std::fs::write(root_path.join("c.txt"), "second").unwrap();
        std::fs::write(root_path.join("e.txt"), "third").unwrap();
        std::fs::write(root_path.join("g.txt"), "fourth").unwrap();
        Fixture {
            _scratch: scratch,
            db,
            root_path,
            native_path,
        }
    }

    fn scope(&self) -> Scope {
        let dir = Dir::open_ambient_dir(&self.native_path, ambient_authority()).unwrap();
        let native = WorkspaceArea::new(dir, self.native_path.clone(), "native", 1 << 20);
        Scope::grant(
            Some(7),
            "projects".to_owned(),
            ContainedRoot::open_ambient(&self.root_path).unwrap(),
            native,
        )
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root_path.join(path)).ok()
    }

    /// `(state, pending, detail)` of every item of the only operation.
    fn items(&self) -> Vec<(String, bool, Option<String>)> {
        let conn = Connection::open(&self.db).unwrap();
        let mut statement = conn
            .prepare(
                "SELECT state, pending, detail FROM native_operation_items
                 WHERE operation_id = (SELECT operation_id FROM native_operations WHERE label = 'Move')
                 ORDER BY ordinal",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn phase(&self) -> Option<String> {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT phase FROM native_operations WHERE label = 'Move'",
                [],
                |row| row.get(0),
            )
            .ok()
    }
}

fn limits(execution_threads: usize) -> Limits {
    Limits {
        execution_threads,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(300),
        codec_slots: 1,
        specification_bytes: 64,
        affected_paths: 8,
        result_slots: 0,
    }
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the test makes of the database right after the physical call, in
/// the same step, before the outcome's recording is submitted.
enum Interfere {
    Nothing,
    /// Takes the database's writer lock on a connection of the test's.
    HoldWriter(Arc<Mutex<Option<Connection>>>),
    /// Records another outcome for the first item.
    Contradict,
    /// Rotates the database generation, as a managed Restore does.
    Rotate,
    /// Removes the database generation marker.
    Unmark,
    /// Asks for the completion right after the call is issued, before its
    /// outcome is recorded; once that is refused, records it and completes.
    FinishFirst,
    /// At `at`, reports on `reached` and waits for `proceed`, so the test can
    /// begin the session's retirement there; with `hold`, then takes the
    /// database's writer lock after the call, as `HoldWriter`.
    Paused {
        at: Point,
        reached: Sender<()>,
        proceed: Receiver<()>,
        hold: Option<Arc<Mutex<Option<Connection>>>>,
    },
}

/// Where `Interfere::Paused` pauses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Point {
    /// The admission committed; the issue permit is not asked for yet.
    BeforePermit,
    /// The issue permit is held; the call is not made yet.
    AfterPermit,
}

enum Pending {
    Identify,
    Operation(Command),
}

/// A continuation job moving `a.txt` to `b.txt` and `c.txt` to `d.txt` (or
/// two other moves) as one ordered plan of one durable operation labelled
/// `Move` (or otherwise): one call, two members. A recording of the call's
/// outcomes handed back without a commit ends it with the typed unresolved
/// result it retains (`Operation::unrecorded`).
struct Moving {
    scope: Arc<Scope>,
    db: PathBuf,
    label: &'static str,
    moves: [(&'static str, &'static str); 2],
    operation: Option<Operation>,
    request: Option<Reservation>,
    held: Option<Reservation>,
    pending: Option<Pending>,
    interfere: Interfere,
    events: Sender<String>,
    /// Set once the call was issued.
    issued: bool,
    /// Set while a completion asked for before the recording is pending.
    premature: bool,
}

const MOVES: [(&str, &str); 2] = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
/// Moves no other operation's paths share.
const UNRELATED: [(&str, &str); 2] = [("e.txt", "f.txt"), ("g.txt", "h.txt")];

impl Moving {
    fn work(fx: &Fixture, interfere: Interfere, events: &Sender<String>) -> Work {
        Moving::work_on(fx, "Move", MOVES, interfere, events)
    }

    fn work_on(
        fx: &Fixture,
        label: &'static str,
        moves: [(&'static str, &'static str); 2],
        interfere: Interfere,
        events: &Sender<String>,
    ) -> Work {
        Work::Continuation(Box::new(Moving {
            scope: Arc::new(fx.scope()),
            db: fx.db.clone(),
            label,
            moves,
            operation: None,
            request: None,
            held: None,
            pending: None,
            interfere,
            events: events.clone(),
            issued: false,
            premature: false,
        }))
    }

    fn hops(&self) -> Vec<Hop> {
        self.moves
            .into_iter()
            .map(|(source, destination)| Hop {
                kind: EntryKind::File,
                source: source.to_owned(),
                destination: destination.to_owned(),
            })
            .collect()
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let reservation = self.request.take().expect("the request unit is held");
        let class = match &pending {
            Pending::Identify => WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class, reservation })
    }

    fn event(&self, event: String) {
        self.events.send(event).unwrap();
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let uncertain = written.uncertain;
        self.request = Some(written.reservation);
        let pending = self.pending.take().expect("a command was pending");
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            other => {
                let name = match &pending {
                    Pending::Identify => "identify",
                    Pending::Operation(command) => command.name(),
                };
                let why = match &other {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                        fault.class.name().to_owned()
                    }
                    WriteOutcome::NotAttempted(refusal) => format!("{refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!(),
                };
                if std::mem::take(&mut self.premature) && matches!(pending, Pending::Operation(Command::Finish)) {
                    self.event(format!("premature finish refused: {why}"));
                    return self.send(Pending::Operation(Command::Record));
                }
                self.event(format!("{name} failed: {why}"));
                let Some(operation) = self.operation.as_mut() else {
                    return Next::Done(Ok(()));
                };
                if !matches!(pending, Pending::Operation(Command::Record)) {
                    operation.halt();
                    return Next::Done(Ok(()));
                }
                // The known outcome is handed back, typed, and retained; the
                // operation, its ownership and every reservation end with
                // the job.
                let recording = crate::jobs::Unrecorded::new(other, disposition, uncertain).unwrap();
                let unrecorded = operation.unrecorded(recording).unwrap();
                let states: Vec<&str> = unrecorded.outcomes.iter().map(|outcome| outcome.state.as_str()).collect();
                self.event(format!(
                    "unrecorded: {}, {}, {}",
                    unrecorded.recording.unresolved.name(),
                    unrecorded.recording.disposition.name(),
                    states.join("/")
                ));
                execution.retain(Arc::new(unrecorded));
                return Next::Done(Ok(()));
            }
        };
        match pending {
            Pending::Identify => {
                let id: OperationId = decision.take().expect("an identifier");
                let authority = execution.own(GENERATION, id.as_str()).unwrap().into_authority();
                let items = self.hops()
                    .iter()
                    .map(|hop| ItemSpec {
                        effect: Effect::Move,
                        path: hop.destination.clone(),
                        source_path: Some(hop.source.clone()),
                        registration_context: None,
                    })
                    .collect();
                let spec = OperationSpec {
                    id,
                    label: self.label.to_owned(),
                    registration_context: None,
                };
                let operation = Operation::new(
                    Arc::clone(&self.scope),
                    GENERATION.to_owned(),
                    spec,
                    items,
                    1 << 20,
                    authority,
                )
                .unwrap();
                self.operation = Some(operation);
                self.send(Pending::Operation(Command::Prepare))
            }
            Pending::Operation(Command::Prepare) => {
                match self.operation.as_mut().unwrap().prepared() {
                    Prepared::Ready => self.send(Pending::Operation(Command::Begin)),
                    Prepared::Failed { error, .. } => Next::Done(Err(error.to_string())),
                }
            }
            Pending::Operation(Command::Begin) => {
                self.operation.as_mut().unwrap().begun();
                self.send(Pending::Operation(Command::Admit(2)))
            }
            Pending::Operation(Command::Admit(count)) => {
                let admission = decision.take::<Admission>().expect("an admission decision");
                let operation = self.operation.as_mut().unwrap();
                match operation.admitted(count, admission) {
                    Admitted::Refused(error) => {
                        self.event(format!("refused: {error}"));
                        self.send(Pending::Operation(Command::Finish))
                    }
                    Admitted::Issue => {
                        self.pause(Point::BeforePermit);
                        let operation = self.operation.as_mut().unwrap();
                        let scope = operation.issue_scope().expect("an admitted call");
                        let issue = match execution.issue(scope) {
                            Ok(issue) => issue,
                            Err(refused) => {
                                operation.withhold(refused.reason()).unwrap();
                                self.event(match refused {
                                    crate::jobs::IssueRefused::Retiring => "withheld".to_owned(),
                                    refused => format!("withheld: {refused:?}"),
                                });
                                return self.send(Pending::Operation(Command::Record));
                            }
                        };
                        self.pause(Point::AfterPermit);
                        let hops = self.hops();
                        let operation = self.operation.as_mut().unwrap();
                        let moved = operation
                            .move_ordered(issue, &hops, || Flow::Continue)
                            .unwrap()
                            .unwrap();
                        self.issued = true;
                        let members = operation.issued().map_or(0, <[_]>::len);
                        self.event(format!("issued {} of {members}", moved.completed.len()));
                        self.interfere();
                        if matches!(self.interfere, Interfere::FinishFirst) {
                            self.premature = true;
                            return self.send(Pending::Operation(Command::Finish));
                        }
                        self.send(Pending::Operation(Command::Record))
                    }
                }
            }
            Pending::Operation(Command::Record) => {
                self.operation.as_mut().unwrap().recorded();
                self.event("recorded".to_owned());
                self.send(Pending::Operation(Command::Finish))
            }
            Pending::Operation(Command::Finish) => {
                let Completed(request) = decision.take().expect("a completion");
                self.event(format!("finished, round requested: {}", request.is_some()));
                // The whole operation was issued and its completion
                // committed: no stop or retirement accepted meanwhile turns
                // it into `cancelled`.
                if self.issued {
                    execution.complete();
                }
                drop(self.operation.take().unwrap().close());
                Next::Done(Ok(()))
            }
            Pending::Operation(Command::Unprepared) => Next::Done(Err("unprepared".to_owned())),
        }
    }

    fn pause(&self, point: Point) {
        if let Interfere::Paused { at, reached, proceed, .. } = &self.interfere
            && *at == point
        {
            reached.send(()).unwrap();
            proceed.recv_timeout(WAIT).unwrap();
        }
    }

    fn interfere(&self) {
        match &self.interfere {
            Interfere::Nothing | Interfere::FinishFirst | Interfere::Paused { hold: None, .. } => {}
            Interfere::HoldWriter(slot) | Interfere::Paused { hold: Some(slot), .. } => {
                let holder = Connection::open(&self.db).unwrap();
                holder.execute_batch("BEGIN IMMEDIATE").unwrap();
                *slot.lock().unwrap() = Some(holder);
            }
            Interfere::Contradict => {
                Connection::open(&self.db)
                    .unwrap()
                    .execute(
                        "UPDATE native_operation_items SET state = 'uncertain', detail = 'another outcome'
                         WHERE ordinal = 0",
                        [],
                    )
                    .unwrap();
            }
            Interfere::Rotate => {
                Connection::open(&self.db)
                    .unwrap()
                    .execute(
                        "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
                        [ROTATED],
                    )
                    .unwrap();
            }
            Interfere::Unmark => {
                Connection::open(&self.db)
                    .unwrap()
                    .execute("DELETE FROM app_meta WHERE key = 'creation_operation_generation'", [])
                    .unwrap();
            }
        }
    }
}

impl Continuation for Moving {
    fn kind(&self) -> &'static str {
        "moving"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: self.operation.as_ref().map(|operation| operation.id().as_str().into()),
            phase: "moving",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let needs = needs(self.hops().len());
                Next::Await(
                    self,
                    Wait::Reserve {
                        class: Class::Ordinary,
                        needs,
                    },
                )
            }
            Completion::Reserved(mut reservation) => {
                self.request = Some(reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap());
                self.held = Some(reservation);
                self.event("reserved".to_owned());
                self.send(Pending::Identify)
            }
            Completion::Written(written) => self.written(execution, written),
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match self.pending.as_ref() {
            Some(Pending::Identify) => identify(w),
            Some(Pending::Operation(command)) => self.operation.as_ref().unwrap().write(*command, None, w),
            None => Err(PersistenceError::Conflict("nothing pending".to_owned())),
        }
    }

    fn records_outcome(&self) -> bool {
        matches!(self.pending, Some(Pending::Operation(Command::Record)))
    }
}

/// A plain job holding the worker until `release` is dropped.
fn occupying(engine: &Engine, submission: u64, project: &str) -> (u64, Receiver<()>, Sender<()>) {
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let id = engine
        .submit(
            submission,
            project,
            Work::Test(Box::new(move |_| {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(WAIT);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    (id, started, release)
}

fn state(engine: &Engine, id: u64) -> JobState {
    engine.status(id).unwrap().state
}

fn outcome_bytes(members: usize) -> Need {
    Need::new(members, members as u64 * RECORDED_ITEM_BYTES)
}

/// The physical call is issued exactly once, after its admission committed;
/// its two known outcomes wait, with their reservation, while another
/// connection holds the database, without a worker; the owner records them
/// while every worker is occupied, and the operation completes. Nothing is
/// left reserved or owned.
#[test]
fn an_issued_call_is_recorded_through_the_write_owner_while_every_worker_is_busy() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let slot = Arc::new(Mutex::new(None));
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::HoldWriter(Arc::clone(&slot)), &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "issued 2 of 2");
    // The effect is public; its outcomes are not recorded yet: the items are
    // admitted and pending, protected and taken as possibly issued.
    assert_eq!((fx.read("b.txt").as_deref(), fx.read("d.txt").as_deref()), (Some("first"), Some("second")));
    assert_eq!(fx.read("a.txt"), None);
    eventually("the record is deferred", || {
        engine.writer_stats().is_some_and(|stats| stats.deferred >= 1)
    });
    assert_eq!(
        fx.items(),
        [("planned".to_owned(), true, None), ("planned".to_owned(), true, None)]
    );
    assert_eq!(engine.resources().in_use(Resource::Outcomes), outcome_bytes(2));
    assert_eq!(state(&engine, id), JobState::Running);
    // The only worker is free while the record waits: it takes other work
    // and stays occupied while the database becomes available.
    let (busy, started, release) = occupying(&engine, 2, "q");
    started.recv_timeout(WAIT).unwrap();
    drop(slot.lock().unwrap().take());
    eventually("the owner recorded the outcomes", || {
        fx.items().iter().all(|(state, ..)| state == "applied")
    });
    assert_eq!(state(&engine, busy), JobState::Running);
    assert_eq!(state(&engine, id), JobState::Running);
    drop(release);
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "recorded");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "finished, round requested: true");
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert!(events.try_recv().is_err(), "the call was issued once");
    assert_eq!(fx.phase().as_deref(), Some("registering"), "applied moves are registered");
    assert!(engine.join().settled());
    assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    assert!(engine.owned_operations(GENERATION).is_empty());
    let stats = engine.writer_stats().unwrap();
    assert_eq!(stats.committed, 6, "identify, prepare, begin, admit, record and finish");
}

/// A record whose commit is confirmed lost is attempted again on a
/// reopened store and recognized: the call is not issued again.
#[test]
fn a_lost_confirmation_of_a_record_is_recognized_without_issuing_again() {
    let fx = Fixture::new();
    let mut store = Store::open_expecting(&fx.db, GENERATION).unwrap();
    // Identify, prepare, begin and admit commit; the record's confirmation
    // is lost.
    store.lose_confirmations(&[false, false, false, false, true]);
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer_with(store).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::Nothing, &events_tx))
        .unwrap()
        .id;
    let seen: Vec<String> = (0..4).map(|_| events.recv_timeout(WAIT).unwrap()).collect();
    assert_eq!(
        seen,
        ["reserved", "issued 2 of 2", "recorded", "finished, round requested: true"]
    );
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    let stats = engine.writer_stats().unwrap();
    assert_eq!((stats.reopens, stats.committed), (1, 6));
    assert!(fx.items().iter().all(|(state, ..)| state == "applied"));
    assert_eq!(fx.read("b.txt").as_deref(), Some("first"));
    assert!(engine.join().settled());
}

/// A completion asked for while the issued call's outcome is not recorded is
/// refused before anything changes: its members are neither recorded as
/// never attempted nor released. Once the outcome is recorded the same
/// operation completes, and the call was issued once.
#[test]
fn a_completion_before_the_issued_calls_recording_is_refused_and_a_later_one_commits() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::FinishFirst, &events_tx))
        .unwrap()
        .id;
    let seen: Vec<String> = (0..5).map(|_| events.recv_timeout(WAIT).unwrap()).collect();
    assert_eq!(seen[..2], ["reserved", "issued 2 of 2"]);
    assert!(seen[2].starts_with("premature finish refused: "), "{seen:?}");
    assert_eq!(seen[3..], ["recorded", "finished, round requested: true"]);
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert!(events.try_recv().is_err(), "the call was issued once");
    assert!(fx.items().iter().all(|(state, ..)| state == "applied"), "{:?}", fx.items());
    assert_eq!(fx.phase().as_deref(), Some("registering"));
    assert_eq!(fx.read("b.txt").as_deref(), Some("first"));
    assert!(engine.join().settled());
}

/// E2C1-R1 F2, SET-01: an authoritative different outcome is never
/// overwritten, and the call's actual outcome (both moves applied, on
/// storage) is not taken for a failure of the effect or dropped. The record
/// conflicts, a failure attempting again does not address, so the write
/// owner hands the request back at once and the job ends with its typed
/// unrecorded result: the actual item outcomes and the unresolved request,
/// nothing waiting, its ownership and every reservation released. The
/// records stay as the contradiction left them, the call pending and
/// protected. The same project's unrelated operation then runs and
/// completes in the same session, a conflicting one is refused against that
/// protection and completes, and recovery can acquire the operation again.
#[test]
fn a_contradicting_record_hands_the_known_outcome_back_and_releases_the_operation() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::Contradict, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "issued 2 of 2");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "record failed: conflict");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "unrecorded: request, not_applied, applied/applied");
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    let contradicted = [
        ("uncertain".to_owned(), true, Some("another outcome".to_owned())),
        ("planned".to_owned(), true, None),
    ];
    assert_eq!(fx.items(), contradicted, "the authoritative record is never overwritten");
    assert_eq!((fx.read("b.txt").as_deref(), fx.read("d.txt").as_deref()), (Some("first"), Some("second")));

    // I: the typed result keeps the actual outcome; nothing else is held.
    let snapshot = engine.status(id).unwrap();
    assert_eq!(snapshot.write, None, "nothing waits");
    let retained = snapshot.result.expect("the typed result is retained");
    let unrecorded = retained.0.downcast_ref::<UnrecordedOutcome>().unwrap();
    assert_eq!((unrecorded.first, unrecorded.outcomes.len()), (0, 2));
    assert!(unrecorded.outcomes.iter().all(|outcome| outcome.state == ItemState::Applied));
    assert_eq!(
        (
            unrecorded.recording.unresolved,
            unrecorded.recording.disposition,
            unrecorded.recording.failure,
            unrecorded.recording.uncertain
        ),
        (
            crate::jobs::writer::Unresolved::Request,
            crate::jobs::Disposition::NotApplied(Some(Failure::Conflict)),
            Some(Failure::Conflict),
            false
        )
    );
    let summary = unrecorded.summary();
    assert_eq!(summary["items"][1]["state"], "applied");
    assert_eq!(summary["recording"]["unresolved"], "request");
    assert!(engine.owned_operations(GENERATION).is_empty(), "its ownership ended with the job");
    for resource in [Resource::Outcomes, Resource::DatabaseRequests, Resource::Continuations] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }

    // B: the same project's unrelated operation runs and completes in the
    // same session; a conflicting one is still refused against the
    // protection the records keep, and completes.
    let unrelated = engine
        .submit(2, "p", Moving::work_on(&fx, "Unrelated", UNRELATED, Interfere::Nothing, &events_tx))
        .unwrap()
        .id;
    let seen: Vec<String> = (0..4).map(|_| events.recv_timeout(WAIT).unwrap()).collect();
    assert_eq!(seen, ["reserved", "issued 2 of 2", "recorded", "finished, round requested: true"]);
    eventually("the unrelated job settled", || state(&engine, unrelated) == JobState::Succeeded);
    assert_eq!(fx.read("f.txt").as_deref(), Some("third"));
    let conflicting = engine
        .submit(3, "p", Moving::work_on(&fx, "Conflicting", MOVES, Interfere::Nothing, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    let refused = events.recv_timeout(WAIT).unwrap();
    assert!(refused.starts_with("refused: "), "{refused}");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "finished, round requested: false");
    eventually("the conflicting job settled", || state(&engine, conflicting) == JobState::Succeeded);

    // C: recovery acquires the operation again in the same session.
    let operation: String = Connection::open(&fx.db)
        .unwrap()
        .query_row("SELECT operation_id FROM native_operations WHERE label = 'Move'", [], |row| row.get(0))
        .unwrap();
    let (acquired_tx, acquired) = mpsc::channel();
    engine
        .submit(
            4,
            "p",
            Work::Test(Box::new(move |execution| {
                acquired_tx.send(execution.own(GENERATION, &operation).is_ok()).unwrap();
                Ok(())
            })),
        )
        .unwrap();
    assert!(acquired.recv_timeout(WAIT).unwrap(), "the operation can be acquired again");
    assert!(events.try_recv().is_err(), "the call was issued once");
    assert_eq!(fx.items(), contradicted);
    let retired = engine.join();
    assert!(retired.complete(), "{retired:?}");
}

/// SET-01, assignment §7, §10, §13 C and G (E2C2-C1-R1 M2, E2C1-C2-R1 F6): a
/// database whose generation was rotated after the effect, as a managed
/// Restore does, or whose generation marker was then removed, invalidates
/// the write owner's authority. The record is refused before its body and
/// handed back at once: the job ends with its known outcome (both moves
/// applied), typed as unresolved for its authority. Physical issue under
/// that generation closed before the hand-back: another operation admitted
/// earlier and not yet issued is refused its permit, withholds its call, and
/// is handed back with its never-issued outcome. The store is closed and
/// nothing is attempted through it again; a later operation's first write is
/// refused unattempted. Every job ends, nothing is owned or abandoned, and
/// the records stay as the admissions left them.
#[test]
fn an_invalid_generation_hands_back_at_once_and_closes_physical_issue() {
    for interfere in [Interfere::Rotate, Interfere::Unmark] {
        let fx = Fixture::new();
        let engine = Engine::new(limits(2)).unwrap();
        engine.start_writer(&fx.db, GENERATION).unwrap();
        let (admitted_tx, admitted) = mpsc::channel();
        let (pause, reached, proceed) = paused(Point::BeforePermit, None);
        let earlier = engine
            .submit(1, "q", Moving::work_on(&fx, "Admitted", UNRELATED, pause, &admitted_tx))
            .unwrap()
            .id;
        assert_eq!(admitted.recv_timeout(WAIT).unwrap(), "reserved");
        reached.recv_timeout(WAIT).unwrap();

        let (events_tx, events) = mpsc::channel();
        let id = engine
            .submit(2, "p", Moving::work(&fx, interfere, &events_tx))
            .unwrap()
            .id;
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "issued 2 of 2");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "record failed: generation");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "unrecorded: authority, unauthorized, applied/applied");
        eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
        let attempts = engine.writer_stats().unwrap().attempts;

        proceed.send(()).unwrap();
        let seen: Vec<String> = (0..3).map(|_| admitted.recv_timeout(WAIT).unwrap()).collect();
        assert_eq!(
            seen,
            [
                "withheld: Unrecordable",
                "record failed: GenerationMismatch",
                "unrecorded: authority, unauthorized, not_applied/not_applied",
            ]
        );
        eventually("the earlier job settled", || state(&engine, earlier) == JobState::Succeeded);
        assert_eq!((fx.read("e.txt").as_deref(), fx.read("f.txt")), (Some("third"), None), "never issued");

        engine
            .submit(3, "r", Moving::work(&fx, Interfere::Nothing, &events_tx))
            .unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "identify failed: GenerationMismatch");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(engine.writer_stats().unwrap().attempts, attempts, "nothing attempted after the latch");
        assert_eq!(
            fx.items(),
            [("planned".to_owned(), true, None), ("planned".to_owned(), true, None)]
        );
        assert_eq!((fx.read("b.txt").as_deref(), fx.read("a.txt")), (Some("first"), None), "issued once");
        assert!(engine.owned_operations(GENERATION).is_empty());
        let retired = engine.join();
        assert!(retired.settled() && retired.abandoned.is_empty(), "{retired:?}");
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }
}

/// The whole settlement capacity is reserved before anything is recorded or
/// issued, and waited for holding nothing.
#[test]
fn the_settlement_capacity_is_reserved_whole_before_anything_is_recorded() {
    let fx = Fixture::new();
    let capacities = Capacities::new([
        (Resource::Continuations, Capacity::counted(4, 0)),
        (Resource::DatabaseRequests, Capacity::counted(4, 0)),
        (
            Resource::Outcomes,
            Capacity {
                total: outcome_bytes(3),
                protected: Need::default(),
            },
        ),
        (Resource::Reads, Capacity::counted(0, 0)),
        (Resource::Specifications, Capacity::counted(0, 0)),
        (Resource::Codecs, Capacity::counted(0, 0)),
    ]);
    let engine = Engine::with_capacities(limits(1), Arc::new(Instant::now), capacities).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let holder = engine
        .resources()
        .reserve(Class::Ordinary, &[(Resource::Outcomes, outcome_bytes(2))])
        .unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::Nothing, &events_tx))
        .unwrap()
        .id;
    eventually("it waits for capacity", || engine.continuations().0 == 1);
    assert!(events.try_recv().is_err());
    assert_eq!(fx.phase(), None, "nothing is recorded");
    assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    drop(holder);
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert_eq!(fx.read("d.txt").as_deref(), Some("second"));
    assert!(engine.join().settled());
}

/// A genuinely incompatible pending effect of another operation refuses the
/// call at its admission at once, precisely, with nothing attempted and
/// nothing waiting or retried.
#[test]
fn an_incompatible_pending_effect_refuses_the_call_at_once() {
    let fx = Fixture::new();
    // Another operation's admitted capture of `a.txt`: two operations never
    // both vacate one entry. (Two pending creations of one name are
    // compatible: the second is refused by the name's exclusive creation.)
    let scope = fx.scope();
    let mut store = Store::open_expecting(&fx.db, GENERATION).unwrap();
    let other = OperationSpec {
        id: OperationId::parse(&format!("{:032x}", 99)).unwrap(),
        label: "Other".to_owned(),
        registration_context: None,
    };
    let (prepared, _dir) = prepare_unsupervised(&mut store, &scope, other, 1 << 20).unwrap();
    let mut executing = prepared
        .begin(vec![ItemSpec {
            effect: Effect::Capture,
            path: "a.txt".to_owned(),
            source_path: None,
            registration_context: None,
        }])
        .unwrap();
    executing.admit_next(1);
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, Interfere::Nothing, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    let refused = events.recv_timeout(WAIT).unwrap();
    assert!(refused.starts_with("refused: ") && refused.contains("a.txt"), "{refused}");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "finished, round requested: false");
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert_eq!(fx.read("a.txt").as_deref(), Some("first"), "nothing was moved");
    assert!(fx.items().iter().all(|(state, pending, _)| state == "not_applied" && !pending));
    assert!(engine.join().settled());
}

/// RS-01 and E2B-R1 F4: under the production configuration's provisional
/// capacities, the whole settlement path of one maximal supported operation
/// (every item of the most affected paths a specification may declare, each
/// path a replacement recording its capture and its publication) can be
/// reserved by ordinary work, and a further one's by protected work, so no
/// supported operation, however many of its outputs replace an incumbent, is
/// refused as unreservable. Reports the measured bounds.
#[test]
fn a_maximal_operations_settlement_fits_the_provisional_capacities() {
    let production = Limits::production();
    let engine = Engine::new(Limits {
        execution_threads: 0,
        ..production
    })
    .unwrap();
    let items = production.affected_paths * crate::durable::MAX_ITEMS_PER_PATH;
    let maximal = needs(items);
    let ledger = engine.resources();
    let ordinary = ledger.reserve(Class::Ordinary, &maximal).unwrap();
    let protected = ledger.reserve(Class::Protected, &maximal).unwrap();
    assert!(ledger.check(Class::Protected, &needs(1)).is_err(), "nothing more is free");
    println!(
        "RS-01: recorded item bound {RECORDED_ITEM_BYTES} bytes (ItemOutcome {} bytes); maximal operation {} paths, {items} items, \
         {} outcome bytes reserved per maximal settlement; provisional outcome capacity {:?}",
        std::mem::size_of::<ItemOutcome>(),
        production.affected_paths,
        maximal[1].1.bytes,
        ledger.capacities().get(Resource::Outcomes),
    );
    drop((ordinary, protected));
    assert!(engine.join().settled());
}

/// A `Paused` interference at `at`, with what reports reaching it and what
/// lets it proceed.
fn paused(at: Point, hold: Option<Arc<Mutex<Option<Connection>>>>) -> (Interfere, Receiver<()>, Sender<()>) {
    let (reached_tx, reached) = mpsc::channel();
    let (proceed, proceed_rx) = mpsc::channel();
    (
        Interfere::Paused {
            at,
            reached: reached_tx,
            proceed: proceed_rx,
            hold,
        },
        reached,
        proceed,
    )
}

fn plain(engine: &Engine, submission: u64) -> Result<crate::jobs::Snapshot, AdmissionError> {
    engine.submit(submission, "other", Work::Test(Box::new(|_| Ok(()))))
}

/// AR-04 and WP2-R1 F1: a call already issued when retirement begins
/// returns after it; its two known outcomes wait, with their reservation,
/// while another connection genuinely holds the database during the drain,
/// and are recorded automatically once it is released, through the write
/// owner, with no new admission and nothing issued again. The committed
/// completion is not turned into `cancelled`, and the retirement completes.
#[test]
fn a_call_issued_before_retirement_is_recorded_during_the_drain_after_real_contention() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let slot = Arc::new(Mutex::new(None));
    let (interfere, reached, proceed) = paused(Point::AfterPermit, Some(Arc::clone(&slot)));
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, interfere, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    reached.recv_timeout(WAIT).unwrap();
    let summary = engine.shutdown_within(Duration::from_secs(30));
    assert_eq!((summary.admission, summary.issuing), (crate::jobs::Admission::Stopping, 1));
    assert!(summary.retiring.is_some());
    assert_eq!(plain(&engine, 2).unwrap_err(), AdmissionError::Closed);
    proceed.send(()).unwrap();
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "issued 2 of 2");
    eventually("the record is deferred", || {
        engine.writer_stats().is_some_and(|stats| stats.deferred >= 1)
    });
    // The known outcomes are kept, reserved, while the record waits.
    assert_eq!(engine.summary().issuing, 0, "the call has returned");
    assert_eq!(
        fx.items(),
        [("planned".to_owned(), true, None), ("planned".to_owned(), true, None)]
    );
    assert_eq!(engine.resources().in_use(Resource::Outcomes), outcome_bytes(2));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(&engine, id), JobState::Running);
    drop(slot.lock().unwrap().take());
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "recorded");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "finished, round requested: true");
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert!(events.try_recv().is_err(), "the call was issued once");
    assert!(fx.items().iter().all(|(state, ..)| state == "applied"), "{:?}", fx.items());
    assert_eq!(fx.phase().as_deref(), Some("registering"), "applied moves are registered");
    assert_eq!((fx.read("a.txt"), fx.read("b.txt").as_deref()), (None, Some("first")));
    let retired = engine.join();
    assert!(retired.complete(), "{retired:?}");
    assert!(retired.abandoned.is_empty() && retired.unfinished.is_empty());
    assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    assert!(engine.writer_closed());
}

/// AR-04: once the retirement's transition has closed physical issue, an
/// admitted call never starts: its permit is refused, its items are recorded
/// as known not applied, which lifts their protection, and nothing is moved.
#[test]
fn no_call_is_issued_after_the_issue_close_transition() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (interfere, reached, proceed) = paused(Point::BeforePermit, None);
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, interfere, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    reached.recv_timeout(WAIT).unwrap();
    // The admission committed: the items are pending, protected.
    assert!(fx.items().iter().all(|(state, pending, _)| state == "planned" && *pending));
    engine.shutdown_within(Duration::from_secs(30));
    proceed.send(()).unwrap();
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "withheld");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "recorded");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "finished, round requested: false");
    eventually("the job settled", || state(&engine, id) == JobState::Cancelled);
    assert_eq!((fx.read("a.txt").as_deref(), fx.read("c.txt").as_deref()), (Some("first"), Some("second")));
    assert_eq!((fx.read("b.txt"), fx.read("d.txt")), (None, None));
    let items = fx.items();
    assert!(
        items.iter().all(|(state, pending, detail)| state == "not_applied"
            && !pending
            && detail.as_deref().is_some_and(|detail| detail.contains("not issued"))),
        "{items:?}"
    );
    assert!(engine.join().complete());
}

/// AR-04 under persistent unavailability: the database stays held beyond the
/// budget. The known outcomes are kept, and attempted, until the drain ends;
/// then the write is ended unsettled and reported abandoned with its
/// operation and phase, never as a physical failure or refusal; the durable
/// records keep the items pending, as possibly issued, for recovery; the
/// retirement reports itself incomplete within its deadline, never renewed by
/// the attempts made meanwhile.
#[test]
fn a_database_unavailable_beyond_the_budget_is_reported_as_incomplete_retirement() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let slot = Arc::new(Mutex::new(None));
    let (interfere, reached, proceed) = paused(Point::AfterPermit, Some(Arc::clone(&slot)));
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(1, "p", Moving::work(&fx, interfere, &events_tx))
        .unwrap()
        .id;
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "reserved");
    reached.recv_timeout(WAIT).unwrap();
    let budget = Duration::from_millis(1500);
    let began = Instant::now();
    engine.shutdown_within(budget);
    let deadline = engine.retirement_deadline().unwrap();
    proceed.send(()).unwrap();
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "issued 2 of 2");
    eventually("the record is submitted", || engine.summary().writing == 1);
    // Polls and a later, longer shutdown never extend the deadline.
    for _ in 0..5 {
        let _ = engine.summary();
        let _ = engine.status(id);
    }
    engine.shutdown_within(Duration::from_secs(60));
    assert_eq!(engine.retirement_deadline(), Some(deadline));
    let retired = engine.join_by(Instant::now() + Duration::from_secs(60));
    let elapsed = began.elapsed();
    assert!(elapsed >= budget - Duration::from_millis(300), "{elapsed:?}");
    assert!(elapsed < budget + Duration::from_millis(700), "{elapsed:?}");
    assert_eq!(events.recv_timeout(WAIT).unwrap(), "record failed: contention");
    assert!(!retired.complete(), "{retired:?}");
    assert!(retired.settled(), "the job itself settled: {retired:?}");
    assert_eq!(retired.abandoned.len(), 1, "{retired:?}");
    let abandoned = &retired.abandoned[0];
    assert_eq!(abandoned.phase, "moving");
    assert_eq!(abandoned.class, WriteClass::Settlement);
    assert_eq!(abandoned.last, Some(crate::persistence::Failure::Contention));
    assert!(!abandoned.uncertain);
    assert!(abandoned.operation.as_deref().is_some_and(|op| op.len() == 32));
    assert_eq!(state(&engine, id), JobState::Cancelled);
    // The effect happened; its records still protect it as possibly issued.
    assert_eq!(fx.read("b.txt").as_deref(), Some("first"));
    assert_eq!(
        fx.items(),
        [("planned".to_owned(), true, None), ("planned".to_owned(), true, None)]
    );
    drop(slot.lock().unwrap().take());
    assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
}

/// A continuation job publishing one file it stages in its operation's
/// directory to `out/p.txt` through `Operation::publish`, trying on its way
/// what the operation and the engine must refuse.
struct Publishing {
    scope: Arc<Scope>,
    operation: Option<Operation>,
    request: Option<Reservation>,
    _held: Option<Reservation>,
    pending: Option<Pending>,
    staged: Option<(HeldWorkspace, Stage)>,
    /// A directory of another workspace area.
    foreign: PathBuf,
    events: Sender<String>,
}

impl Publishing {
    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let reservation = self.request.take().expect("the request unit is held");
        let class = match &pending {
            Pending::Identify => WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class, reservation })
    }

    fn event(&self, event: impl Into<String>) {
        self.events.send(event.into()).unwrap();
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        self.request = Some(written.reservation);
        let pending = self.pending.take().expect("a command was pending");
        let decision = match (written.outcome, &pending) {
            (WriteOutcome::Committed(decision), _) => decision,
            // The first begin is sent without an intent.
            (WriteOutcome::Failed(fault), Pending::Operation(Command::Begin)) => {
                self.event(format!("begin refused: {}", fault.detail));
                let operation = self.operation.as_mut().unwrap();
                let item = || ItemSpec {
                    effect: Effect::Publish,
                    path: "out/p.txt".to_owned(),
                    source_path: None,
                    registration_context: None,
                };
                operation.intend(vec![item()]).unwrap();
                assert!(operation.intend(vec![item()]).is_err(), "the intent is given once");
                return self.send(Pending::Operation(Command::Begin));
            }
            (other, _) => return Next::Done(Err(format!("{other:?}"))),
        };
        match pending {
            Pending::Identify => {
                let id: OperationId = decision.take().unwrap();
                let authority = execution.own(GENERATION, id.as_str()).unwrap().into_authority();
                let spec = OperationSpec {
                    id,
                    label: "Publish".to_owned(),
                    registration_context: None,
                };
                let operation = Operation::preparing(Arc::clone(&self.scope), GENERATION.to_owned(), spec, 1 << 20, authority);
                self.operation = Some(operation.unwrap());
                self.send(Pending::Operation(Command::Prepare))
            }
            Pending::Operation(Command::Prepare) => {
                let operation = self.operation.as_mut().unwrap();
                assert!(matches!(operation.prepared(), Prepared::Ready));
                let workspace = operation.area().unwrap().create().unwrap();
                let mut writer = workspace.create_stage("p", 1024).unwrap();
                writer.write(b"published once").unwrap();
                let stage = writer.finish().unwrap();
                self.staged = Some((workspace.hold_expendable().ok().unwrap(), stage));
                self.send(Pending::Operation(Command::Begin))
            }
            Pending::Operation(Command::Begin) => {
                let operation = self.operation.as_mut().unwrap();
                operation.begun();
                // Staging of another operation's area is never taken: it is
                // handed back as it was.
                let foreign = WorkspaceArea::new(
                    Dir::open_ambient_dir(&self.foreign, ambient_authority()).unwrap(),
                    self.foreign.clone(),
                    "work",
                    1 << 20,
                )
                .expendable_residue();
                let elsewhere = foreign.create().unwrap();
                let mut writer = elsewhere.create_stage("p", 1024).unwrap();
                writer.write(b"another operation's").unwrap();
                let stage = writer.finish().unwrap();
                let elsewhere = elsewhere.hold_expendable().ok().unwrap();
                let (refused, handed_back, _) = operation.hold_candidate(elsewhere, stage).unwrap_err();
                assert!(handed_back.is_some_and(|held| held.expendable()), "{refused}");
                let (workspace, stage) = self.staged.take().unwrap();
                assert!(workspace.expendable());
                operation.hold_candidate(workspace, stage).unwrap();
                self.event("candidate held");
                self.send(Pending::Operation(Command::Admit(1)))
            }
            Pending::Operation(Command::Admit(count)) => {
                let operation = self.operation.as_mut().unwrap();
                let admission = decision.take::<Admission>().unwrap();
                assert!(matches!(operation.admitted(count, admission), Admitted::Issue));
                let scope = operation.issue_scope().unwrap();
                // No permit for an operation the job does not own.
                let foreign = IssueScope {
                    operation: "0123456789abcdef0123456789abcdef".to_owned(),
                    ..scope.clone()
                };
                assert_eq!(execution.issue(foreign).err(), Some(crate::jobs::IssueRefused::NotOwned));
                // A permit of another call of this operation issues nothing.
                let other = execution.issue(IssueScope { count: 2, ..scope.clone() }).unwrap();
                let refused = operation.publish(other, || Flow::Continue).unwrap_err();
                self.events.send(format!("other call refused: {refused}")).unwrap();
                let issue = execution.issue(scope.clone()).unwrap();
                let returned = operation.publish(issue, || Flow::Continue).unwrap();
                self.events.send(format!("published: {returned:?}")).unwrap();
                // The call is issued once: an equivalent permit authorizes
                // nothing further.
                assert!(operation.issue_scope().is_none());
                let again = execution.issue(scope).unwrap();
                let refused = operation.publish(again, || Flow::Continue).unwrap_err();
                self.event(format!("second issue refused: {refused}"));
                self.send(Pending::Operation(Command::Record))
            }
            Pending::Operation(Command::Record) => {
                let operation = self.operation.as_mut().unwrap();
                operation.recorded();
                operation.release_candidate().unwrap();
                self.event("recorded");
                self.send(Pending::Operation(Command::Finish))
            }
            Pending::Operation(Command::Finish) => {
                let Completed(request) = decision.take().unwrap();
                self.event(format!("finished, round requested: {}", request.is_some()));
                execution.complete();
                drop(self.operation.take().unwrap().close());
                Next::Done(Ok(()))
            }
            Pending::Operation(Command::Unprepared) => Next::Done(Err("unprepared".to_owned())),
        }
    }
}

impl Continuation for Publishing {
    fn kind(&self) -> &'static str {
        "publishing"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: self.operation.as_ref().map(|operation| operation.id().as_str().into()),
            phase: "publishing",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => Next::Await(
                self,
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs: needs(1),
                },
            ),
            Completion::Reserved(mut reservation) => {
                self.request = Some(reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap());
                self._held = Some(reservation);
                self.send(Pending::Identify)
            }
            Completion::Written(written) => self.written(execution, written),
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match self.pending.as_ref() {
            Some(Pending::Identify) => identify(w),
            Some(Pending::Operation(command)) => self.operation.as_ref().unwrap().write(*command, None, w),
            None => Err(PersistenceError::Conflict("nothing pending".to_owned())),
        }
    }
}

/// E2C1, E2B-R1 F11: through the write owner, an operation prepared without
/// its intent refuses to begin; given its intent once, it begins. Its staged
/// candidate, expendable until then, is held retained before its admission.
/// The engine refuses a permit for an operation the job does not own; a
/// permit of another call of the operation, and an equivalent permit once
/// the call was issued, issue nothing: the operation state keeps the one
/// call to one effect. The outcome is recorded once, the file published
/// once, and the completion commits.
#[test]
fn a_publication_is_issued_once_under_its_own_permit_after_its_intent() {
    let fx = Fixture::new();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine
        .submit(
            1,
            "p",
            Work::Continuation(Box::new(Publishing {
                scope: Arc::new(fx.scope()),
                operation: None,
                request: None,
                _held: None,
                pending: None,
                staged: None,
                foreign: {
                    let foreign = fx.root_path.parent().unwrap().join("foreign");
                    std::fs::create_dir(&foreign).unwrap();
                    foreign
                },
                events: events_tx,
            })),
        )
        .unwrap()
        .id;
    let event = || events.recv_timeout(WAIT).unwrap();
    assert!(event().starts_with("begin refused: "), "an operation without intent does not begin");
    assert_eq!(event(), "candidate held");
    assert!(event().contains("the issue permit is not this call's"));
    assert_eq!(event(), "published: Applied");
    assert!(event().starts_with("second issue refused: "));
    assert_eq!(event(), "recorded");
    assert!(event().starts_with("finished, round requested: "));
    eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    assert_eq!(fx.read("out/p.txt").as_deref(), Some("published once"));
    let (state, pending): (String, bool) = Connection::open(&fx.db)
        .unwrap()
        .query_row(
            "SELECT state, pending FROM native_operation_items
             WHERE operation_id = (SELECT operation_id FROM native_operations WHERE label = 'Publish')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((state.as_str(), pending), ("applied", true));
    // The candidate's emptied workspace was removed once the outcome was
    // recorded; only the operation's marker is left.
    let directories: Vec<_> = std::fs::read_dir(&fx.native_path).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(directories.len(), 1, "{directories:?}");
    let left: Vec<_> = std::fs::read_dir(&directories[0]).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, [".creatorcrate-operation"]);
    assert!(engine.join().settled());
}

/// What [`Independent`] does next (EA-12).
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Admits, issues and records item `n` alone, wherever it lies.
    Call(usize),
    /// Admits and issues item `n`, then asks for the completion before its
    /// outcome is recorded; once that is refused, records it.
    Early(usize),
    /// Admits item `n` and is lost before issuing it.
    Lose(usize),
    /// Completes the execution.
    Finish,
}

/// Four independent single-hop moves (a→b, c→d, e→f, g→h) of one recorded
/// intent, executed through the write owner in the order `steps` gives:
/// an item deferred by its caller is passed over, a later one admitted at
/// its own ordinal (`Operation::at`), and the completion records whatever
/// was never admitted.
struct Independent {
    scope: Arc<Scope>,
    steps: std::collections::VecDeque<Step>,
    operation: Option<Operation>,
    request: Option<Reservation>,
    _held: Option<Reservation>,
    pending: Option<Pending>,
    events: Sender<String>,
    early: bool,
    lose: bool,
}

const INDEPENDENT: [(&str, &str); 4] = [("a.txt", "b.txt"), ("c.txt", "d.txt"), ("e.txt", "f.txt"), ("g.txt", "h.txt")];

impl Independent {
    fn work(fx: &Fixture, steps: &[Step], events: &Sender<String>) -> Work {
        Work::Continuation(Box::new(Independent {
            scope: Arc::new(fx.scope()),
            steps: steps.iter().copied().collect(),
            operation: None,
            request: None,
            _held: None,
            pending: None,
            events: events.clone(),
            early: false,
            lose: false,
        }))
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let reservation = self.request.take().expect("the request unit is held");
        let class = match &pending {
            Pending::Identify => WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class, reservation })
    }

    fn event(&self, event: String) {
        self.events.send(event).unwrap();
    }

    /// The next step: a call placed at its own item, or the completion.
    fn step(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Some(step) = self.steps.pop_front() else {
            return Next::Done(Ok(()));
        };
        let operation = self.operation.as_mut().unwrap();
        match step {
            Step::Finish => self.send(Pending::Operation(Command::Finish)),
            Step::Call(n) | Step::Early(n) | Step::Lose(n) => {
                operation.at(n).unwrap();
                self.early = matches!(step, Step::Early(_));
                // Lost once its admission commits, before its issue.
                self.lose = matches!(step, Step::Lose(_));
                let _ = execution;
                self.send(Pending::Operation(Command::Admit(1)))
            }
        }
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        self.request = Some(written.reservation);
        let pending = self.pending.take().expect("a command was pending");
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            other if matches!(pending, Pending::Operation(Command::Finish)) && std::mem::take(&mut self.early) => {
                self.event(format!("early finish refused: {}", matches!(other, WriteOutcome::Failed(_))));
                return self.send(Pending::Operation(Command::Record));
            }
            other => return Next::Done(Err(format!("{other:?}"))),
        };
        match pending {
            Pending::Identify => {
                let id: OperationId = decision.take().unwrap();
                let authority = execution.own(GENERATION, id.as_str()).unwrap().into_authority();
                let items = INDEPENDENT
                    .iter()
                    .map(|(source, destination)| ItemSpec {
                        effect: Effect::Move,
                        path: (*destination).to_owned(),
                        source_path: Some((*source).to_owned()),
                        registration_context: None,
                    })
                    .collect();
                let spec = OperationSpec { id, label: "Move".to_owned(), registration_context: None };
                let operation = Operation::new(Arc::clone(&self.scope), GENERATION.to_owned(), spec, items, 1 << 20, authority);
                self.operation = Some(operation.unwrap());
                self.send(Pending::Operation(Command::Prepare))
            }
            Pending::Operation(Command::Prepare) => {
                assert!(matches!(self.operation.as_mut().unwrap().prepared(), Prepared::Ready));
                self.send(Pending::Operation(Command::Begin))
            }
            Pending::Operation(Command::Begin) => {
                self.operation.as_mut().unwrap().begun();
                self.step(execution)
            }
            Pending::Operation(Command::Admit(count)) => {
                let operation = self.operation.as_mut().unwrap();
                let first = operation.next();
                assert!(matches!(operation.admitted(count, decision.take::<Admission>().unwrap()), Admitted::Issue));
                if self.lose {
                    self.event(format!("lost after admitting {first}"));
                    return Next::Done(Ok(()));
                }
                let scope = operation.issue_scope().unwrap();
                assert_eq!(scope.first, first, "the permit names the call's own ordinal");
                let issue = execution.issue(scope).unwrap();
                let (source, destination) = INDEPENDENT[first];
                let hop = Hop { kind: EntryKind::File, source: source.to_owned(), destination: destination.to_owned() };
                operation.move_ordered(issue, &[hop], || Flow::Continue).unwrap().unwrap();
                let issued = operation.issued().is_some();
                self.event(format!("moved {first}"));
                if self.early {
                    // Completing now would record an issued item as never
                    // attempted: refused.
                    assert!(issued);
                    return self.send(Pending::Operation(Command::Finish));
                }
                self.send(Pending::Operation(Command::Record))
            }
            Pending::Operation(Command::Record) => {
                self.operation.as_mut().unwrap().recorded();
                self.step(execution)
            }
            Pending::Operation(Command::Finish) => {
                let Completed(request) = decision.take().unwrap();
                let operation = self.operation.take().unwrap();
                self.event(format!("finished: {}, {}", request.is_some(), operation.after_registration().as_str()));
                execution.complete();
                drop(operation.close());
                Next::Done(Ok(()))
            }
            Pending::Operation(Command::Unprepared) => Next::Done(Err("unprepared".to_owned())),
        }
    }
}

impl Continuation for Independent {
    fn kind(&self) -> &'static str {
        "independent"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: self.operation.as_ref().map(|operation| operation.id().as_str().into()),
            phase: "independent",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: needs(4) }),
            Completion::Reserved(mut reservation) => {
                self.request = Some(reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap());
                self._held = Some(reservation);
                self.send(Pending::Identify)
            }
            Completion::Written(written) => self.written(execution, written),
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match self.pending.as_ref() {
            Some(Pending::Identify) => identify(w),
            Some(Pending::Operation(command)) => self.operation.as_ref().unwrap().write(*command, None, w),
            None => Err(PersistenceError::Conflict("nothing pending".to_owned())),
        }
    }
}

/// Runs an [`Independent`] execution of `steps` to its end; returns its
/// events and the job's terminal state.
fn independent(fx: &Fixture, steps: &[Step]) -> (Vec<String>, JobState) {
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&fx.db, GENERATION).unwrap();
    let (events_tx, events) = mpsc::channel();
    let id = engine.submit(1, "p", Independent::work(fx, steps, &events_tx)).unwrap().id;
    eventually("the job settled", || !matches!(state(&engine, id), JobState::Running | JobState::Queued));
    let settled = state(&engine, id);
    assert!(engine.join().settled());
    drop(events_tx);
    (events.try_iter().collect(), settled)
}

/// EA-12 A–E, I, K: item 0 deferred by its caller, item 1 and item 3 are
/// admitted, issued and recorded before it at their own ordinals; item 0,
/// then item 2, follow. Nothing is renumbered: each record holds its own
/// item's outcome, every file moved once, and the completion records every
/// item as its call established it.
#[test]
fn independent_items_execute_out_of_order_at_their_own_ordinals_and_complete_whole() {
    let fx = Fixture::new();
    let (events, settled) =
        independent(&fx, &[Step::Call(1), Step::Call(3), Step::Call(0), Step::Call(2), Step::Finish]);
    assert_eq!(settled, JobState::Succeeded, "{events:?}");
    assert_eq!(events[..4], ["moved 1", "moved 3", "moved 0", "moved 2"]);
    // Every applied item is eligible: the first registration round is
    // requested over the items in their recorded order.
    assert_eq!(events[4], "finished: true, cleanup", "{events:?}");
    let items = fx.items();
    assert_eq!(items.iter().map(|(state, _, _)| state.as_str()).collect::<Vec<_>>(), ["applied"; 4]);
    for (source, destination) in INDEPENDENT {
        assert_eq!(fx.read(source), None);
        assert!(fx.read(destination).is_some(), "{destination}");
    }
    assert_eq!(fx.phase().as_deref(), Some("registering"));
}

/// EA-12 F, J: a stop-like completion while items 0 and 2 are still
/// deferred records exactly them as never attempted, the executed items 1
/// and 3 keeping their applied outcomes; nothing is inferred from position.
#[test]
fn a_completion_with_deferred_items_records_only_those_never_admitted() {
    let fx = Fixture::new();
    let (events, settled) = independent(&fx, &[Step::Call(1), Step::Call(3), Step::Finish]);
    assert_eq!(settled, JobState::Succeeded, "{events:?}");
    let items = fx.items();
    let states: Vec<_> = items.iter().map(|(state, pending, _)| (state.as_str(), *pending)).collect();
    assert_eq!(states, [("not_applied", false), ("applied", true), ("not_applied", false), ("applied", true)]);
    assert_eq!(items[0].2.as_deref(), Some(crate::durable::NOT_ATTEMPTED));
    assert_eq!(items[2].2.as_deref(), Some(crate::durable::NOT_ATTEMPTED));
    assert_eq!((fx.read("a.txt").as_deref(), fx.read("e.txt").as_deref()), (Some("first"), Some("third")));
    assert_eq!((fx.read("d.txt").as_deref(), fx.read("h.txt").as_deref()), (Some("second"), Some("fourth")));
}

/// EA-12 G: a completion asked for while an out-of-order item's call is
/// issued and unrecorded is refused; once recorded, the completion records
/// the three items never admitted around it.
#[test]
fn a_completion_never_overwrites_an_issued_out_of_order_item() {
    let fx = Fixture::new();
    let (events, settled) = independent(&fx, &[Step::Early(2), Step::Finish]);
    assert_eq!(settled, JobState::Succeeded, "{events:?}");
    assert_eq!(events[..2], ["moved 2", "early finish refused: true"]);
    let states: Vec<_> = fx.items().into_iter().map(|(state, _, _)| state).collect();
    assert_eq!(states, ["not_applied", "not_applied", "applied", "not_applied"]);
}

/// EA-12 H: a job lost after admitting item 3 out of order, item 2 already
/// applied: the records keep item 3 pending, so taken as possibly issued
/// and protected, and items 0 and 1 planned and never admitted; a
/// completion of runs including item 3 is refused from the records alone,
/// while the runs of items never admitted are recordable.
#[test]
fn a_lost_out_of_order_admission_stays_pending_for_recovery() {
    let fx = Fixture::new();
    let (events, _) = independent(&fx, &[Step::Call(2), Step::Lose(3)]);
    assert_eq!(events, ["moved 2", "lost after admitting 3"]);
    let states: Vec<_> = fx.items().into_iter().map(|(state, pending, _)| (state, pending)).collect();
    assert_eq!(
        states,
        [
            ("planned".to_owned(), false),
            ("planned".to_owned(), false),
            ("applied".to_owned(), true),
            ("planned".to_owned(), true)
        ]
    );
    let mut store = Store::open_expecting(&fx.db, GENERATION).unwrap();
    let id: String = Connection::open(&fx.db)
        .unwrap()
        .query_row("SELECT operation_id FROM native_operations WHERE label = 'Move'", [], |row| row.get(0))
        .unwrap();
    let id = OperationId::parse(&id).unwrap();
    let refused = store.write(|w| crate::durable::record_completion(w, &id, Phase::Cleanup, [0..2, 3..4]));
    assert!(matches!(refused, Err(PersistenceError::Conflict(ref why)) if why.contains("item 3")), "{refused:?}");
    let pending = store.write(|w| w.pending_effects(Some(7), "projects", &OperationId::parse(&"0".repeat(32)).unwrap())).unwrap();
    assert_eq!(pending.iter().map(|effect| effect.ordinal).collect::<Vec<_>>(), [2, 3]);
}
