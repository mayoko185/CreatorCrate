use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{
    Authority, Class, Completion, Engine, Execution, JobState, Limits, Need, Next, Resource, Wait,
    Work,
};
use crate::persistence::records::{NewOperation, OperationId, Write};
use crate::persistence::tests::{GENERATION, database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const WAIT: Duration = Duration::from_secs(10);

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

fn operation_id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

/// Whether the operation record `n` exists, read on a connection of its
/// own.
fn recorded(path: &Path, n: u8) -> bool {
    let reader = Connection::open(path).unwrap();
    reader
        .query_row(
            "SELECT count(*) FROM native_operations WHERE operation_id = ?1",
            [operation_id(n).as_str()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

/// A connection holding the database's writer lock until it is dropped.
fn hold_writer(path: &Path) -> Connection {
    let holder = Connection::open(path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    holder
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Report {
    operation: u8,
    request: Option<RequestId>,
    outcome: String,
    units: usize,
    /// The committed attempt's decision.
    decision: Option<&'static str>,
}

fn outcome_name(outcome: &WriteOutcome) -> String {
    match outcome {
        WriteOutcome::Committed(_) => "committed".to_owned(),
        WriteOutcome::Failed(fault) => format!("failed: {}", fault.class.name()),
        WriteOutcome::Unsettled(fault) => {
            assert!(fault.class.recoverable(), "{fault:?}");
            "unsettled".to_owned()
        }
        WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
    }
}

/// A continuation that records operation `operation` through the session's
/// write owner and reports the completion.
struct Recording {
    operation: u8,
    class: WriteClass,
    /// Takes the ownership of its operation first, and names it.
    own: bool,
    /// Names this generation instead of the session's.
    generation: Option<&'static str>,
    /// Reserves a database request unit for its write.
    reserve: bool,
    panic_in_write: bool,
    authority: Option<Authority>,
    reports: Sender<Report>,
    /// Waited for, holding the worker, before its write is submitted.
    gate: Option<Receiver<()>>,
}

impl Recording {
    fn work(operation: u8, reports: &Sender<Report>) -> Recording {
        Recording {
            operation,
            class: WriteClass::Ordinary,
            own: true,
            generation: None,
            reserve: true,
            panic_in_write: false,
            authority: None,
            reports: reports.clone(),
            gate: None,
        }
    }

    fn into_work(self) -> Work {
        Work::Continuation(Box::new(self))
    }
}

impl Continuation for Recording {
    fn kind(&self) -> &'static str {
        "recording"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.generation.unwrap_or(GENERATION).into()),
            operation: Some(operation_id(self.operation).as_str().into()),
            phase: "preparing",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                if let Some(gate) = self.gate.take() {
                    let _ = gate.recv_timeout(WAIT);
                }
                if self.own {
                    let owned = execution
                        .own(GENERATION, operation_id(self.operation).as_str())
                        .unwrap();
                    self.authority = Some(owned.into_authority());
                }
                let reservation = if self.reserve {
                    execution
                        .reserve(
                            Class::Ordinary,
                            &[(Resource::DatabaseRequests, Need::count(1))],
                        )
                        .unwrap()
                } else {
                    crate::jobs::Reservation::empty(Class::Ordinary)
                };
                let class = self.class;
                Next::Await(self, Wait::Write { class, reservation })
            }
            Completion::Written(written) => {
                let units = written.reservation.holds(Resource::DatabaseRequests).count;
                let (outcome, decision) = match written.outcome {
                    WriteOutcome::Committed(decision) => {
                        ("committed".to_owned(), decision.take::<&'static str>())
                    }
                    other => (outcome_name(&other), None),
                };
                self.reports
                    .send(Report {
                        operation: self.operation,
                        request: written.request,
                        outcome,
                        units,
                        decision,
                    })
                    .unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        assert!(!self.panic_in_write, "the write attempt panicked");
        // Recognizes its own committed effect, as every attempted write must.
        if write.operation(&operation_id(self.operation))?.is_some() {
            return Ok(Decision::new("recognized"));
        }
        write.insert_operation(&NewOperation {
            id: operation_id(self.operation),
            label: "Archive".to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: format!("op-{:032x}", self.operation),
            registration_context: None,
        })?;
        Ok(Decision::new("inserted"))
    }
}

struct Fixture {
    _scratch: Scratch,
    path: PathBuf,
    engine: Engine,
    reports: Sender<Report>,
    received: Receiver<Report>,
}

fn fixture(execution_threads: usize) -> Fixture {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let engine = Engine::new(limits(execution_threads)).unwrap();
    engine.start_writer(&path, GENERATION).unwrap();
    let (reports, received) = mpsc::channel();
    Fixture {
        _scratch: scratch,
        path,
        engine,
        reports,
        received,
    }
}

fn stats(engine: &Engine) -> Stats {
    engine.writer_stats().unwrap()
}

/// A plain job of `project` that holds its worker until `release` is
/// dropped or sent to.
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

#[test]
fn contention_is_met_at_once_and_deferred_without_a_worker() {
    let f = fixture(1);
    let holder = hold_writer(&f.path);
    let submitted = Instant::now();
    let id = f
        .engine
        .submit(1, "a", Recording::work(1, &f.reports).into_work())
        .unwrap()
        .id;
    eventually("the first attempt met the held writer", || stats(&f.engine).deferred >= 1);
    // The connection's own busy timeout would have taken 5 s.
    assert!(submitted.elapsed() < Duration::from_secs(2), "{:?}", submitted.elapsed());
    assert_eq!(state(&f.engine, id), JobState::Running);
    // The waiting write holds no worker: the only one serves another job.
    let (other, started, release) = occupying(&f.engine, 2, "b");
    started.recv_timeout(WAIT).unwrap();
    drop(release);
    eventually("the other job settled", || state(&f.engine, other) == JobState::Succeeded);
    assert!(!recorded(&f.path, 1));
    let deferred = stats(&f.engine).deferred;
    std::thread::sleep(Duration::from_millis(300));
    assert!(stats(&f.engine).deferred > deferred, "attempted again, paused");

    drop(holder);
    let report = f.received.recv_timeout(WAIT).unwrap();
    assert_eq!(report.outcome, "committed");
    assert_eq!(report.units, 1, "the request unit is given back");
    assert!(recorded(&f.path, 1));
    eventually("the job settled", || state(&f.engine, id) == JobState::Succeeded);
    assert!(f.engine.join().settled());
}

#[test]
fn the_write_owner_commits_while_every_worker_is_occupied() {
    let f = fixture(2);
    let holder = hold_writer(&f.path);
    let id = f
        .engine
        .submit(1, "a", Recording::work(1, &f.reports).into_work())
        .unwrap()
        .id;
    eventually("the write is deferred", || stats(&f.engine).deferred >= 1);
    let (first, first_started, first_release) = occupying(&f.engine, 2, "b");
    let (second, second_started, second_release) = occupying(&f.engine, 3, "c");
    first_started.recv_timeout(WAIT).unwrap();
    second_started.recv_timeout(WAIT).unwrap();

    // Both workers are occupied when the database becomes available: the
    // owner commits on its own.
    drop(holder);
    eventually("the owner committed", || recorded(&f.path, 1));
    assert_eq!(state(&f.engine, first), JobState::Running);
    assert_eq!(state(&f.engine, second), JobState::Running);
    // Its completion waits for a worker to resume the continuation.
    assert_eq!(state(&f.engine, id), JobState::Running);
    assert!(f.received.try_recv().is_err());
    drop((first_release, second_release));
    assert_eq!(f.received.recv_timeout(WAIT).unwrap().outcome, "committed");
    eventually("the job settled", || state(&f.engine, id) == JobState::Succeeded);
    assert!(f.engine.join().settled());
}

#[test]
fn opening_is_prompt_and_deferred_while_another_connection_holds_the_database() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    // An exclusive lock keeps every other connection from reading at all,
    // so even opening and configuring meets contention.
    let holder = Connection::open(&path).unwrap();
    holder
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
        .unwrap();
    let engine = Engine::new(limits(1)).unwrap();
    let started = Instant::now();
    engine.start_writer(&path, GENERATION).unwrap();
    eventually("an opening was deferred", || stats(&engine).open_deferred >= 1);
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    let (reports, received) = mpsc::channel();
    let id = engine
        .submit(1, "a", Recording::work(1, &reports).into_work())
        .unwrap()
        .id;
    std::thread::sleep(Duration::from_millis(200));
    assert!(received.try_recv().is_err());
    assert_eq!(state(&engine, id), JobState::Running);
    drop(holder);
    assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "committed");
    assert!(recorded(&path, 1));
    assert!(stats(&engine).open_attempts >= 2);
    assert!(engine.join().settled());
}

#[test]
fn each_completion_carries_its_request_and_authority_is_checked_first() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let engine = Engine::new(limits(2)).unwrap();
    // The owner may also be handed a store already opened.
    engine
        .start_writer_with(crate::persistence::Store::open_writer(&path, GENERATION).unwrap())
        .unwrap();
    assert_eq!(
        engine.start_writer(&path, GENERATION).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists,
        "one write owner per session"
    );
    let (reports, received) = mpsc::channel();
    let mut owned = Vec::new();
    for n in 1..=3u8 {
        owned.push(
            engine
                .submit(u64::from(n), &format!("p{n}"), Recording::work(n, &reports).into_work())
                .unwrap()
                .id,
        );
    }
    let mut foreign = Recording::work(4, &reports);
    foreign.generation = Some("ffffffffffffffffffffffffffffffff");
    let mut unowned = Recording::work(5, &reports);
    unowned.own = false;
    let mut unreserved = Recording::work(6, &reports);
    unreserved.reserve = false;
    let mut settlement = Recording::work(7, &reports);
    settlement.class = WriteClass::Settlement;
    for (n, work) in [(4, foreign), (5, unowned), (6, unreserved), (7, settlement)] {
        engine.submit(n, &format!("p{n}"), work.into_work()).unwrap();
    }
    let mut reports: Vec<Report> = (0..7).map(|_| received.recv_timeout(WAIT).unwrap()).collect();
    reports.sort_by_key(|report| report.operation);
    let outcomes: Vec<(u8, &str)> = reports
        .iter()
        .map(|report| (report.operation, report.outcome.as_str()))
        .collect();
    assert_eq!(
        outcomes,
        [
            (1, "committed"),
            (2, "committed"),
            (3, "committed"),
            (4, "not attempted: GenerationMismatch"),
            (5, "not attempted: Unauthorized"),
            (6, "not attempted: Unreserved"),
            (7, "committed"),
        ]
    );
    // Only what was authorized was written.
    for (n, written) in [(1, true), (2, true), (3, true), (4, false), (5, false), (6, false), (7, true)] {
        assert_eq!(recorded(&path, n), written, "operation {n}");
    }
    // Every accepted request has its own identity in this one session, and
    // each completion went to the job that made the request.
    let accepted: Vec<RequestId> = reports.iter().filter_map(|report| report.request).collect();
    assert_eq!(accepted.len(), 6, "only the unreserved request was refused before acceptance");
    assert!(accepted.iter().all(|request| request.session == accepted[0].session));
    let mut sequences: Vec<u64> = accepted.iter().map(|request| request.sequence).collect();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(sequences.len(), 6);
    assert!(reports[5].request.is_none());
    for id in owned {
        eventually("the job settled", || state(&engine, id) == JobState::Succeeded);
    }
    assert!(engine.join().settled());
    assert_eq!(
        engine.resources().in_use(Resource::DatabaseRequests),
        Need::default()
    );
}

#[test]
fn a_panicking_write_is_rolled_back_and_its_continuation_delivered_back() {
    let f = fixture(1);
    let mut panicking = Recording::work(1, &f.reports);
    panicking.panic_in_write = true;
    let id = f.engine.submit(1, "a", panicking.into_work()).unwrap().id;
    // The attempt changed nothing of its continuation, which gets the
    // failure and decides; its job, its ownership and its units are intact
    // until it does.
    let report = f.received.recv_timeout(WAIT).unwrap();
    assert_eq!(report.outcome, "failed: panicked");
    assert_eq!(report.units, 1);
    eventually("the job settled", || state(&f.engine, id) == JobState::Succeeded);
    assert!(!recorded(&f.path, 1));
    assert!(f.engine.owned_operations(GENERATION).is_empty());
    assert_eq!(stats(&f.engine).failed, 1);
    // The owner goes on serving.
    f.engine
        .submit(2, "b", Recording::work(2, &f.reports).into_work())
        .unwrap();
    assert_eq!(f.received.recv_timeout(WAIT).unwrap().outcome, "committed");
    assert!(f.engine.join().settled());
    assert_eq!(
        f.engine.resources().in_use(Resource::DatabaseRequests),
        Need::default()
    );
    assert_eq!(
        f.engine.resources().in_use(Resource::Continuations),
        Need::default()
    );
}

/// AR-04 and WP2-R1 F1: retirement is not a cancellation of settlement.
/// Through the drain the owner goes on attempting the request it held when
/// retirement began, at its own pace, and accepts a settlement request
/// submitted afterwards; only an ordinary request submitted afterwards is
/// refused unattempted, known not applied. Once real contention from another
/// connection ends, both held requests commit, and the retirement completes.
#[test]
fn retirement_goes_on_attempting_what_is_held_and_accepts_settlement() {
    let f = fixture(3);
    let holder = hold_writer(&f.path);
    let held = f
        .engine
        .submit(1, "a", Recording::work(1, &f.reports).into_work())
        .unwrap()
        .id;
    eventually("the write is deferred", || stats(&f.engine).deferred >= 1);
    let mut gates = Vec::new();
    for (n, class) in [(2, WriteClass::Ordinary), (3, WriteClass::Settlement)] {
        let (go, gate) = mpsc::channel();
        let mut recording = Recording::work(n, &f.reports);
        recording.class = class;
        recording.gate = Some(gate);
        f.engine
            .submit(u64::from(n), &format!("p{n}"), recording.into_work())
            .unwrap();
        gates.push(go);
    }
    eventually("both wait before their writes", || f.engine.summary().running == 3);
    f.engine.shutdown_within(Duration::from_secs(30));
    let deferred = stats(&f.engine).deferred;
    gates[0].send(()).unwrap();
    let refused = f.received.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (refused.operation, refused.outcome.as_str(), refused.request),
        (2, "not attempted: Retired", None)
    );
    gates[1].send(()).unwrap();
    eventually("both held writes are attempted again during the drain", || {
        stats(&f.engine).deferred >= deferred + 2
    });
    assert_eq!(state(&f.engine, held), JobState::Running);
    drop(holder);
    let mut committed: Vec<(u8, String)> = (0..2)
        .map(|_| f.received.recv_timeout(WAIT).unwrap())
        .map(|report| (report.operation, report.outcome))
        .collect();
    committed.sort();
    assert_eq!(committed, [(1, "committed".to_owned()), (3, "committed".to_owned())]);
    let retired = f.engine.join();
    assert!(retired.complete(), "{retired:?}");
    assert!(f.engine.writer_closed());
    assert_eq!((recorded(&f.path, 1), recorded(&f.path, 2), recorded(&f.path, 3)), (true, false, true));
    assert!(f.engine.owned_operations(GENERATION).is_empty());
    assert_eq!(f.engine.resources().in_use(Resource::DatabaseRequests), Need::default());
}

/// At the end of the drain the owner ends what it still holds, delivering
/// each unsettled with its last failure and recording it as abandoned for
/// the retirement report; the workers and the owner end, nothing stays
/// reserved or owned, and nothing was recorded.
#[test]
fn the_drain_end_abandons_what_is_held_and_join_reclaims_the_owner() {
    let f = fixture(2);
    let holder = hold_writer(&f.path);
    let id = f
        .engine
        .submit(1, "a", Recording::work(1, &f.reports).into_work())
        .unwrap()
        .id;
    eventually("the write is deferred", || stats(&f.engine).deferred >= 1);
    let attempts = stats(&f.engine).attempts;
    let began = Instant::now();
    let retired = f.engine.join_by(began + Duration::from_millis(600));
    assert!(began.elapsed() < Duration::from_millis(900), "{:?}", began.elapsed());
    assert!(retired.settled() && retired.writer_joined && !retired.complete(), "{retired:?}");
    assert_eq!(retired.abandoned.len(), 1);
    let abandoned = &retired.abandoned[0];
    assert_eq!(
        (abandoned.job, abandoned.class, abandoned.phase, abandoned.last, abandoned.uncertain),
        (id, WriteClass::Ordinary, "preparing", Some(Failure::Contention), false)
    );
    assert_eq!(abandoned.operation.as_deref(), Some(operation_id(1).as_str()));
    let report = f.received.recv_timeout(WAIT).unwrap();
    assert_eq!(report.outcome, "unsettled");
    assert_eq!(report.units, 1);
    assert!(stats(&f.engine).attempts > attempts, "attempted during the drain");
    assert_eq!(state(&f.engine, id), JobState::Cancelled);
    assert!(f.engine.writer_closed());
    assert_eq!(f.engine.workers().0, 0);
    assert_eq!(f.engine.workers().2, 0);
    assert!(f.engine.owned_operations(GENERATION).is_empty());
    assert_eq!(
        f.engine.resources().in_use(Resource::DatabaseRequests),
        Need::default()
    );
    drop(holder);
    assert!(!recorded(&f.path, 1));
}

/// What a completion tells its client: never attempted is certainly not
/// applied, retirement included; an earlier attempt that may have committed
/// makes any outcome short of a commit uncertain; invalid authority is
/// unauthorized.
#[test]
fn a_completion_reports_its_disposition_exactly() {
    let written = |outcome: WriteOutcome, uncertain: bool| Written {
        request: None,
        outcome,
        uncertain,
        reservation: crate::jobs::Reservation::empty(Class::Ordinary),
    };
    let contention = Fault {
        class: Failure::Contention,
        uncertain: false,
        detail: String::new(),
        earlier: None,
    };
    for (outcome, uncertain, disposition) in [
        (WriteOutcome::NotAttempted(Refusal::Retired), false, Disposition::NotApplied(None)),
        (WriteOutcome::NotAttempted(Refusal::Retired), true, Disposition::Uncertain),
        (WriteOutcome::NotAttempted(Refusal::Unauthorized), false, Disposition::Unauthorized),
        (
            WriteOutcome::Unsettled(contention.clone()),
            false,
            Disposition::NotApplied(Some(Failure::Contention)),
        ),
        (WriteOutcome::Unsettled(contention), true, Disposition::Uncertain),
        (WriteOutcome::Committed(Decision::none()), true, Disposition::Committed),
    ] {
        assert_eq!(written(outcome, uncertain).disposition(), disposition);
    }
}

/// Selects every request in turn, as the owner does, recording the order.
fn order(pending: &mut Vec<(WriteClass, u64, Instant)>, now: Instant) -> Vec<(WriteClass, u64)> {
    let mut turn = true;
    let mut served = Vec::new();
    while let Some(index) = select(pending.iter().copied(), now, &mut turn) {
        let (class, sequence, _) = pending.remove(index);
        served.push((class, sequence));
    }
    served
}

#[test]
fn settlement_and_other_writes_take_turns_oldest_first() {
    use WriteClass::{Ordinary, Settlement};
    let now = Instant::now();
    let later = now + Duration::from_secs(60);
    let mut pending = vec![
        (Ordinary, 1, now),
        (Ordinary, 2, now),
        (Settlement, 6, now),
        (Ordinary, 3, now),
        (Settlement, 4, now),
        (Settlement, 9, later),
        (Settlement, 5, now),
        (Ordinary, 7, now),
    ];
    assert_eq!(
        order(&mut pending, now),
        [
            (Settlement, 4),
            (Ordinary, 1),
            (Settlement, 5),
            (Ordinary, 2),
            (Settlement, 6),
            (Ordinary, 3),
            // Settlement has nothing eligible left: ordinary writes go on.
            (Ordinary, 7),
        ]
    );
    // A deferred request is not eligible before its time, retirement or not:
    // its pause is kept through the drain.
    assert_eq!(pending, [(Settlement, 9, later)]);
    assert_eq!(order(&mut pending, later), [(Settlement, 9)]);
}

/// WP1-R1 F1: the owner's own store, the store exclusive startup hands over
/// and a reopened store all report contention at once; nothing else changes
/// any other connection's busy timeout.
#[test]
fn every_store_the_owner_uses_is_prompt_and_other_connections_keep_their_timeout() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    // As the session's exclusive startup opens it.
    let startup = Store::open_expecting(&path, GENERATION).unwrap();
    assert_eq!(startup.busy_timeout_ms(), 5000);
    startup.make_prompt().unwrap();
    assert_eq!(startup.busy_timeout_ms(), 0);
    startup.close().unwrap();
    let opened = Store::open_writer(&path, GENERATION).unwrap();
    assert_eq!(opened.busy_timeout_ms(), 0);
    opened.close().unwrap();
    let other = Store::open(&path).unwrap();
    assert_eq!(other.busy_timeout_ms(), 5000);
    other.close().unwrap();
}

/// WP1-R1 F1: a store handed over from startup with the ordinary five-second
/// busy timeout meets contention from a second connection at once in its
/// first attempt.
#[test]
fn a_store_handed_over_from_startup_meets_contention_at_once() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let startup = Store::open_expecting(&path, GENERATION).unwrap();
    assert_eq!(startup.busy_timeout_ms(), 5000);
    let engine = Engine::new(limits(1)).unwrap();
    let holder = hold_writer(&path);
    engine.start_writer_with(startup).unwrap();
    let (reports, received) = mpsc::channel();
    let submitted = Instant::now();
    let id = engine
        .submit(1, "a", Recording::work(1, &reports).into_work())
        .unwrap()
        .id;
    eventually("the first attempt met the held writer", || stats(&engine).deferred >= 1);
    assert!(submitted.elapsed() < Duration::from_secs(2), "{:?}", submitted.elapsed());
    assert_eq!(state(&engine, id), JobState::Running);
    drop(holder);
    let report = received.recv_timeout(WAIT).unwrap();
    assert_eq!((report.outcome.as_str(), report.decision), ("committed", Some("inserted")));
    assert!(recorded(&path, 1));
    assert!(engine.join().settled());
}

/// WP1-R1 F3: storage that cannot be opened yet is a recoverable failure: it
/// is opened again after a pause, never latched, and the request it holds
/// settles once the database is available.
#[test]
fn a_recoverable_opening_failure_is_attempted_again_and_never_latched() {
    let scratch = Scratch::new();
    let prepared = database(&scratch, "prepared.db", Some(EFFECTS_SQL));
    let path = scratch.path.join("app.db");
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&path, GENERATION).unwrap();
    let (reports, received) = mpsc::channel();
    let id = engine
        .submit(1, "a", Recording::work(1, &reports).into_work())
        .unwrap()
        .id;
    eventually("openings were deferred", || stats(&engine).open_deferred >= 2);
    assert!(received.try_recv().is_err(), "nothing was delivered while unavailable");
    assert_eq!(state(&engine, id), JobState::Running);
    std::fs::rename(&prepared, &path).unwrap();
    let report = received.recv_timeout(WAIT).unwrap();
    assert_eq!(report.outcome, "committed");
    assert!(recorded(&path, 1));
    // A later request is accepted and served too.
    engine
        .submit(2, "b", Recording::work(2, &reports).into_work())
        .unwrap();
    assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "committed");
    assert!(engine.join().settled());
}

/// WP1-R1 F3: a database of another generation retires the owner's
/// authority: what it holds and what comes is refused, never attempted.
#[test]
fn a_retired_generation_refuses_what_is_held_and_what_comes() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let other = "ffffffffffffffffffffffffffffffff";
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer(&path, other).unwrap();
    let (reports, received) = mpsc::channel();
    for n in 1..=2u8 {
        let mut work = Recording::work(n, &reports);
        work.generation = Some(other);
        work.own = false;
        engine.submit(u64::from(n), &format!("p{n}"), work.into_work()).unwrap();
        let report = received.recv_timeout(WAIT).unwrap();
        assert_eq!(report.outcome, "not attempted: GenerationMismatch");
    }
    assert!(!recorded(&path, 1) && !recorded(&path, 2));
    assert_eq!(stats(&engine).attempts, 0);
    assert!(engine.join().settled());
}

/// E2C1-C2-R1 F7 and §10: a store that cannot be opened because the file is
/// not a database latches the owner with the typed class the accepted
/// shared types give it (`Refusal::Invalid(Corruption)`), never untyped
/// text, and closes physical issue under the owner's generation: what comes
/// is refused unattempted, and an admitted call's permit is refused.
#[test]
fn an_opening_that_finds_the_authority_invalid_is_typed_and_closes_issue() {
    let scratch = Scratch::new();
    let path = scratch.path.join("app.db");
    std::fs::write(&path, vec![0x5a_u8; 8192]).unwrap();
    let engine = Engine::new(limits(2)).unwrap();
    engine.start_writer(&path, GENERATION).unwrap();
    let (reports, received) = mpsc::channel();
    let mut work = Recording::work(1, &reports);
    work.own = false;
    engine.submit(1, "p1", work.into_work()).unwrap();
    assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "not attempted: Invalid(Corruption)");
    let (_, ask, answer, release) = issuing(&engine, 2, "q", GENERATION, 9);
    ask.send(()).unwrap();
    assert_eq!(answer.recv_timeout(WAIT).unwrap(), Some(crate::jobs::IssueRefused::Unrecordable));
    release.send(()).unwrap();
    assert_eq!(stats(&engine).attempts, 0);
    assert!(engine.join().settled());
}

/// WP1-R1 F3 and uncertain commit: a commit that reports a storage failure
/// may have taken effect. The owner reopens its store and attempts again,
/// and the attempt recognizes the committed effect from the records: the
/// decision delivered is the replay's, and nothing was done twice.
#[test]
fn an_uncertain_commit_is_reconciled_by_its_replay_on_a_reopened_store() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let mut startup = Store::open_expecting(&path, GENERATION).unwrap();
    startup.lose_confirmations(&[true]);
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer_with(startup).unwrap();
    let (reports, received) = mpsc::channel();
    engine
        .submit(1, "a", Recording::work(1, &reports).into_work())
        .unwrap();
    let report = received.recv_timeout(WAIT).unwrap();
    assert_eq!((report.outcome.as_str(), report.decision), ("committed", Some("recognized")));
    let stats = stats(&engine);
    assert_eq!((stats.attempts, stats.deferred, stats.reopens, stats.committed), (2, 1, 1, 1));
    assert!(recorded(&path, 1));
    assert!(engine.join().settled());
}

/// A continuation whose write recognizes nothing of its own effect: each
/// attempt records another operation (`20 + attempt`), as an unkeyed change
/// that cannot tell its own commit from another request's would apply
/// again. With `again` false it declines a repetition after an uncertain
/// commit (`Continuation::retries_uncertain`).
struct Unkeyed {
    again: bool,
    attempts: AtomicUsize,
    reports: Sender<(String, Disposition)>,
}

impl Continuation for Unkeyed {
    fn kind(&self) -> &'static str {
        "unkeyed"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let reservation = execution
                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                    .unwrap();
                Next::Await(
                    self,
                    Wait::Write {
                        class: WriteClass::Ordinary,
                        reservation,
                    },
                )
            }
            Completion::Written(written) => {
                let disposition = written.disposition();
                let outcome = match &written.outcome {
                    WriteOutcome::Committed(_) => "committed".to_owned(),
                    other => outcome_name(other),
                };
                self.reports.send((outcome, disposition)).unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        write.insert_operation(&NewOperation {
            id: operation_id(20 + attempt as u8),
            label: "Archive".to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: format!("op-unkeyed-{attempt}"),
            registration_context: None,
        })?;
        Ok(Decision::none())
    }

    fn retries_uncertain(&self) -> bool {
        self.again
    }
}

/// F-02: a write that cannot recognize its own committed effect is never
/// attempted again after an uncertain commit. Its first attempt commits but
/// its confirmation is lost (an actual commit reported as an I/O failure):
/// it is delivered at once, uncertain, neither a commit nor a failure known
/// not applied, and attempted no more (one record, one attempt); the store
/// is reopened and the owner commits the next request at once, holding
/// nothing. The same write keeping the default is attempted again, and so
/// applies twice: the policy is the continuation's alone, and every other
/// write is reconciled by its next attempt exactly as before.
#[test]
fn an_uncertain_commit_of_a_write_without_its_own_record_is_never_attempted_again() {
    for again in [false, true] {
        let scratch = Scratch::new();
        let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
        let mut startup = Store::open_expecting(&path, GENERATION).unwrap();
        startup.lose_confirmations(&[true]);
        let engine = Engine::new(limits(1)).unwrap();
        engine.start_writer_with(startup).unwrap();
        let (sent, delivered) = mpsc::channel();
        let unkeyed = Unkeyed {
            again,
            attempts: AtomicUsize::new(0),
            reports: sent,
        };
        engine.submit(1, "a", Work::Continuation(Box::new(unkeyed))).unwrap();
        let (outcome, disposition) = delivered.recv_timeout(WAIT).unwrap();
        let before = stats(&engine);
        if again {
            assert_eq!((outcome.as_str(), disposition), ("committed", Disposition::Committed));
            assert!(recorded(&path, 20) && recorded(&path, 21), "the default repeats a write that recognizes nothing");
            assert_eq!((before.attempts, before.reopens, before.committed), (2, 1, 1));
        } else {
            assert_eq!((outcome.as_str(), disposition), ("failed: io", Disposition::Uncertain));
            assert!(recorded(&path, 20) && !recorded(&path, 21), "applied exactly once");
            assert_eq!(
                (before.attempts, before.deferred, before.reopens, before.failed, before.committed),
                (1, 0, 1, 1, 0)
            );
        }
        let (reports, received) = mpsc::channel();
        engine.submit(2, "b", Recording::work(1, &reports).into_work()).unwrap();
        assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "committed");
        assert!(engine.join().settled());
        assert_eq!(stats(&engine).attempts, before.attempts + 1, "the uncertain write was never attempted again");
        assert!(!recorded(&path, 22));
        assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    }
}

/// A continuation that decides from its attempt: each attempt records its
/// own operation; the first then fails for contention, so it rolls back.
struct Deciding {
    attempts: AtomicUsize,
    decided: Sender<(String, Option<usize>)>,
}

impl Continuation for Deciding {
    fn kind(&self) -> &'static str {
        "deciding"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let reservation = execution
                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                    .unwrap();
                Next::Await(
                    self,
                    Wait::Write {
                        class: WriteClass::Ordinary,
                        reservation,
                    },
                )
            }
            Completion::Written(written) => {
                let report = match written.outcome {
                    WriteOutcome::Committed(decision) => ("committed".to_owned(), decision.take::<usize>()),
                    other => (outcome_name(&other), None),
                };
                self.decided.send(report).unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        write.insert_operation(&NewOperation {
            id: operation_id(10 + attempt as u8),
            label: "Archive".to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: format!("op-{attempt}"),
            registration_context: None,
        })?;
        if attempt == 0 {
            return Err(PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            )));
        }
        Ok(Decision::new(attempt))
    }
}

/// WP1-R1 F4: only the committed attempt's typed decision reaches the
/// continuation; the decision and effects of the attempt that rolled back
/// leave nothing behind.
#[test]
fn only_the_committed_attempts_decision_is_delivered() {
    let f = fixture(1);
    let (decided_tx, decided) = mpsc::channel();
    f.engine
        .submit(
            1,
            "a",
            Work::Continuation(Box::new(Deciding {
                attempts: AtomicUsize::new(0),
                decided: decided_tx,
            })),
        )
        .unwrap();
    assert_eq!(
        decided.recv_timeout(WAIT).unwrap(),
        ("committed".to_owned(), Some(1))
    );
    assert!(!recorded(&f.path, 10), "the rolled-back attempt's effect is gone");
    assert!(recorded(&f.path, 11));
    assert_eq!(stats(&f.engine).deferred, 1);
    assert!(f.engine.join().settled());
}

/// A failure a test makes the attempt numbered (from 1) end with, after the
/// attempt's own write.
type Inject = Box<dyn Fn(usize) -> Option<PersistenceError> + Send>;

fn injected(code: i32) -> PersistenceError {
    PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(code),
        Some("injected".to_owned()),
    ))
}

/// What a [`Keeping`] continuation was handed back: the outcome, its
/// disposition, and the typed unresolved settlement a known outcome's
/// continuation hands back with it (`Unrecorded`), `None` once committed.
#[derive(Debug)]
struct Kept {
    operation: u8,
    outcome: String,
    disposition: Disposition,
    unrecorded: Option<Unrecorded>,
}

/// A continuation that records operation `operation` as a write that, with
/// `outcome`, records a known physical outcome (`records_outcome`), and
/// reports what it is handed back. Its attempts fail as `inject` decides.
struct Keeping {
    operation: u8,
    outcome: bool,
    attempts: AtomicUsize,
    inject: Inject,
    reports: Sender<Kept>,
    /// The job's ownership of its operation, kept while it waits.
    authority: Option<Authority>,
}

impl Keeping {
    fn work(operation: u8, outcome: bool, inject: Inject, reports: &Sender<Kept>) -> Work {
        Work::Continuation(Box::new(Keeping {
            operation,
            outcome,
            attempts: AtomicUsize::new(0),
            inject,
            reports: reports.clone(),
            authority: None,
        }))
    }
}

impl Continuation for Keeping {
    fn kind(&self) -> &'static str {
        "keeping"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: Some(operation_id(self.operation).as_str().into()),
            phase: "record",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let owned = execution.own(GENERATION, operation_id(self.operation).as_str()).unwrap();
                self.authority = Some(owned.into_authority());
                let reservation = execution
                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                    .unwrap();
                Next::Await(
                    self,
                    Wait::Write {
                        class: WriteClass::Settlement,
                        reservation,
                    },
                )
            }
            Completion::Written(written) => {
                let disposition = written.disposition();
                let outcome = match &written.outcome {
                    WriteOutcome::Committed(_) => "committed".to_owned(),
                    WriteOutcome::Failed(fault) => format!("failed: {}", fault.class.name()),
                    WriteOutcome::Unsettled(fault) => format!("unsettled: {}", fault.class.name()),
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                };
                let unrecorded = Unrecorded::new(written.outcome, disposition, written.uncertain);
                self.reports
                    .send(Kept {
                        operation: self.operation,
                        outcome,
                        disposition,
                        unrecorded,
                    })
                    .unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if write.operation(&operation_id(self.operation))?.is_none() {
            write.insert_operation(&NewOperation {
                id: operation_id(self.operation),
                label: "Archive".to_owned(),
                project_id: Some(7),
                root_label: "projects".to_owned(),
                private_dir: format!("op-{:032x}", self.operation),
                registration_context: None,
            })?;
        }
        match (self.inject)(attempt) {
            Some(error) => Err(error),
            None => Ok(Decision::none()),
        }
    }

    fn records_outcome(&self) -> bool {
        self.outcome
    }
}

/// SET-01, assignment §13 D and E. D: a write recording a known outcome
/// that meets a recoverable failure is held, reported deferred with its
/// class and that the store is being reopened, and attempted again
/// automatically until it commits, never handed back meanwhile. E: a write
/// recording a known outcome commits, but its confirmation is lost (an
/// actual commit, reported as an I/O failure); the owner reopens its store
/// and attempts it again, and that attempt meets a failure that attempting
/// again does not address. It is handed back at once (never kept), as the
/// request's own failure, with its uncertainty sticky: disposition
/// uncertain, never known not applied, while the owner goes on committing
/// an unrelated write. The first attempt's commit stands in the records,
/// nothing is retained, and retirement abandons nothing.
#[test]
fn a_known_outcome_is_recorded_through_recoverable_failures_and_handed_back_uncertain() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let mut startup = Store::open_expecting(&path, GENERATION).unwrap();
    startup.lose_confirmations(&[true]);
    let engine = Engine::new(limits(2)).unwrap();
    engine.start_writer_with(startup).unwrap();
    let (kept_tx, kept) = mpsc::channel();

    // E: the first attempt commits and loses its confirmation.
    let conflict: Inject =
        Box::new(|attempt| (attempt >= 2).then(|| PersistenceError::Conflict("contradicted".to_owned())));
    let id = engine.submit(1, "b", Keeping::work(2, true, conflict, &kept_tx)).unwrap().id;
    let handed = kept.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (handed.operation, handed.outcome.as_str(), handed.disposition),
        (2, "failed: conflict", Disposition::Uncertain)
    );
    let unrecorded = handed.unrecorded.unwrap();
    assert_eq!(
        (unrecorded.unresolved, unrecorded.failure, unrecorded.uncertain),
        (Unresolved::Request, Some(Failure::Conflict), true)
    );
    let held = stats(&engine);
    assert_eq!((held.attempts, held.reopens, held.failed), (2, 1, 1), "{held:?}");
    assert!(recorded(&path, 2), "the lost confirmation's commit stands");
    eventually("its job ended", || state(&engine, id) == JobState::Succeeded);
    assert!(engine.owned_operations(GENERATION).is_empty(), "nothing is kept owned");

    // D: two recoverable failures, then the commit, without any other help.
    let (go, gate) = mpsc::channel::<()>();
    let io: Inject = Box::new(move |attempt| match attempt {
        1 => Some(injected(rusqlite::ffi::SQLITE_IOERR)),
        2 => {
            let _ = gate.recv_timeout(WAIT);
            Some(injected(rusqlite::ffi::SQLITE_IOERR))
        }
        _ => None,
    });
    let recovering = engine.submit(2, "a", Keeping::work(1, true, io, &kept_tx)).unwrap().id;
    eventually("the recording is deferred for reopening", || {
        engine.status(recovering).unwrap().write
            == Some(crate::jobs::WriteView::Deferred { reason: "io", uncertain: false, reopening: true })
    });
    assert!(kept.try_recv().is_err(), "a recoverable failure hands nothing back");
    go.send(()).unwrap();
    let committed = kept.recv_timeout(WAIT).unwrap();
    assert_eq!((committed.operation, committed.outcome.as_str()), (1, "committed"));
    assert!(committed.unrecorded.is_none());
    let after = stats(&engine);
    assert_eq!((after.attempts, after.reopens, after.committed, after.failed), (5, 3, 1, 1), "{after:?}");
    assert!(recorded(&path, 1));
    // The owner goes on: an unrelated operation's write commits.
    let (reports, received) = mpsc::channel();
    engine.submit(3, "c", Recording::work(3, &reports).into_work()).unwrap();
    assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "committed");
    let retired = engine.join();
    assert!(retired.complete(), "{retired:?}");
    assert!(retired.abandoned.is_empty());
    assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
}

/// SET-02, assignment §13 F: `SQLITE_LOCKED` invalidates the owner's
/// connection, not its session. The first one a request meets closes the
/// store, which is reopened, and the request is attempted again there and
/// commits. A request that meets it again on the reopened connection is a
/// reproducible failure of its own: delivered once, as failed and known not
/// applied, after exactly one reopening, never latched and never attempted
/// in a loop; the owner then serves later work through the same session.
#[test]
fn a_lock_reopens_the_connection_and_a_reproducible_one_is_the_requests_own() {
    let f = fixture(2);
    let (kept_tx, kept) = mpsc::channel();
    let once: Inject = Box::new(|attempt| (attempt == 1).then(|| injected(rusqlite::ffi::SQLITE_LOCKED)));
    f.engine.submit(1, "p1", Keeping::work(1, true, once, &kept_tx)).unwrap();
    let resolved = kept.recv_timeout(WAIT).unwrap();
    assert_eq!((resolved.operation, resolved.outcome.as_str()), (1, "committed"));
    let after = stats(&f.engine);
    assert_eq!((after.attempts, after.reopens, after.deferred, after.failed), (2, 1, 1, 0), "{after:?}");
    assert!(recorded(&f.path, 1));

    let always: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_LOCKED)));
    let id = f.engine.submit(2, "p2", Keeping::work(2, true, always, &kept_tx)).unwrap().id;
    let reproduced = kept.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (reproduced.operation, reproduced.outcome.as_str(), reproduced.disposition),
        (2, "failed: locked", Disposition::NotApplied(Some(Failure::Locked)))
    );
    assert_eq!(reproduced.unrecorded.unwrap().unresolved, Unresolved::Request);
    let after = stats(&f.engine);
    assert_eq!((after.attempts, after.reopens, after.failed), (4, 2, 1), "{after:?}");
    eventually("its job ended", || state(&f.engine, id) == JobState::Succeeded);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(stats(&f.engine).attempts, 4, "never attempted again");
    assert!(!recorded(&f.path, 2));

    f.engine.submit(3, "p3", Recording::work(3, &f.reports).into_work()).unwrap();
    assert_eq!(f.received.recv_timeout(WAIT).unwrap().outcome, "committed");
    assert!(recorded(&f.path, 3), "the session was not latched");
    let retired = f.engine.join();
    assert!(retired.complete(), "{retired:?}");
}

/// E2C1-C3-R1 F1: a known outcome's recording held after its first
/// `SQLITE_LOCKED`, while the store is closed for reopening, is ended by the
/// owner's latch when the reopening finds the database invalid (here a file
/// that is not a database, renamed over it by the request's own first
/// attempt, so the order is fixed). It is handed back with the latch as its
/// actual terminal cause, unresolved for its authority, not for its own
/// lock; the lock stays its earlier failure, its detail kept, nothing
/// uncertain made certain, and nothing is attempted again.
#[test]
fn a_request_held_after_a_lock_and_ended_by_the_latch_reports_the_latch() {
    let f = fixture(1);
    let (kept_tx, kept) = mpsc::channel();
    let path = f.path.clone();
    let lock_then_invalidate: Inject = Box::new(move |attempt| {
        (attempt == 1).then(|| {
            let garbage = path.with_extension("garbage");
            std::fs::write(&garbage, vec![0x5a_u8; 8192]).unwrap();
            std::fs::rename(&garbage, &path).unwrap();
            injected(rusqlite::ffi::SQLITE_LOCKED)
        })
    });
    let id = f.engine.submit(1, "p1", Keeping::work(1, true, lock_then_invalidate, &kept_tx)).unwrap().id;
    let handed = kept.recv_timeout(WAIT).unwrap();
    assert_eq!((handed.operation, handed.outcome.as_str()), (1, "failed: corruption"));
    assert_eq!(handed.disposition, Disposition::NotApplied(Some(Failure::Corruption)));
    let unrecorded = handed.unrecorded.unwrap();
    assert_eq!(
        (unrecorded.unresolved, unrecorded.failure, unrecorded.earlier, unrecorded.uncertain),
        (Unresolved::Authority, Some(Failure::Corruption), Some(Failure::Locked), false)
    );
    assert!(unrecorded.detail.starts_with("locked: "), "{}", unrecorded.detail);
    eventually("its job ended", || state(&f.engine, id) == JobState::Succeeded);
    assert_eq!(stats(&f.engine).attempts, 1, "never attempted again");
    assert!(f.engine.join().settled());
}

/// A plain job of `project` that owns operation `operation` of `generation`
/// and asks for the permit of its one-item call once `ask` says so, holding
/// that permit, if given, until `release` says so; it reports whether the
/// permit was refused, and why.
fn issuing(
    engine: &Engine,
    submission: u64,
    project: &str,
    generation: &'static str,
    operation: u8,
) -> (u64, Sender<()>, Receiver<Option<crate::jobs::IssueRefused>>, Sender<()>) {
    let (ask, asked) = mpsc::channel::<()>();
    let (answer, answered) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let id = engine
        .submit(
            submission,
            project,
            Work::Test(Box::new(move |execution| {
                let owned = execution.own(generation, operation_id(operation).as_str()).unwrap();
                let _authority = owned.into_authority();
                let _ = asked.recv_timeout(WAIT);
                let scope = crate::jobs::IssueScope {
                    generation: generation.to_owned(),
                    operation: operation_id(operation).as_str().to_owned(),
                    first: 0,
                    count: 1,
                    action: crate::jobs::IssueAction::Effect,
                };
                let issue = execution.issue(scope);
                answer.send(issue.as_ref().err().copied()).unwrap();
                let _ = released.recv_timeout(WAIT);
                drop(issue);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    (id, ask, answered, release)
}

/// SET-01, assignment §7, §10, §13 C and G (E2C1-C2-R1 F6): one request's
/// failure that attempting again does not address is its own, a known
/// outcome's recording included: it is handed back at once and the owner
/// goes on. A failure that invalidates the authority (here a corruption
/// class, injected after the attempt's own write) latches the owner and
/// closes physical issue under its generation first: a call admitted before
/// and not yet issued is refused its permit, a call already issued keeps
/// its permit until it returns, and another generation's call is still
/// issued. The store is closed and nothing is attempted through it again:
/// every held request is handed back at once with its last failure (a known
/// outcome's as unresolved for its authority), the one that met the failure
/// too, and later work is refused unattempted at once, so no job stays
/// waiting and nothing is abandoned at retirement.
#[test]
fn invalid_authority_hands_back_at_once_and_closes_physical_issue() {
    let f = fixture(4);
    let (kept_tx, kept) = mpsc::channel();
    // Operation-local first: a persistent failure is delivered, a known
    // outcome's recording included, as the request's own; the owner goes on.
    let constraint: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_CONSTRAINT)));
    let local = f.engine.submit(1, "p1", Keeping::work(1, true, constraint, &kept_tx)).unwrap().id;
    let delivered = kept.recv_timeout(WAIT).unwrap();
    assert_eq!((delivered.operation, delivered.outcome.as_str()), (1, "failed: persistent"));
    assert_eq!(delivered.disposition, Disposition::NotApplied(Some(Failure::Persistent)));
    assert_eq!(delivered.unrecorded.unwrap().unresolved, Unresolved::Request);
    eventually("its job ended", || state(&f.engine, local) == JobState::Succeeded);
    f.engine.submit(2, "p2", Recording::work(2, &f.reports).into_work()).unwrap();
    assert_eq!(f.received.recv_timeout(WAIT).unwrap().outcome, "committed");

    // A call already issued, and one admitted but not yet issued.
    let (_, ask_issued, issued, release_issued) = issuing(&f.engine, 3, "q1", GENERATION, 30);
    ask_issued.send(()).unwrap();
    assert_eq!(issued.recv_timeout(WAIT).unwrap(), None, "issued before the latch");
    let (_, ask_late, late_issue, release_late) = issuing(&f.engine, 4, "q2", GENERATION, 31);
    eventually("both hold their workers", || f.engine.summary().running == 2);

    // A known outcome's recording held after a recoverable failure.
    let io: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_IOERR)));
    let held = f.engine.submit(5, "p5", Keeping::work(5, true, io, &kept_tx)).unwrap().id;
    eventually("it is held again", || {
        f.engine.status(held).is_ok_and(|status| {
            status.write == Some(crate::jobs::WriteView::Deferred { reason: "io", uncertain: false, reopening: true })
        })
    });
    let corruption: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_CORRUPT)));
    let invalid = f.engine.submit(6, "p6", Keeping::work(6, true, corruption, &kept_tx)).unwrap().id;
    let mut handed: Vec<(u8, String, Option<(Unresolved, Option<Failure>)>)> = (0..2)
        .map(|_| kept.recv_timeout(WAIT).unwrap())
        .map(|kept| {
            let unrecorded = kept.unrecorded.map(|unrecorded| (unrecorded.unresolved, unrecorded.earlier));
            (kept.operation, kept.outcome, unrecorded)
        })
        .collect();
    handed.sort_by_key(|(operation, ..)| *operation);
    // The held request's terminal cause is the latch, its own earlier
    // failure kept beside it (C3-R1 F1).
    assert_eq!(
        handed,
        [
            (5, "failed: corruption".to_owned(), Some((Unresolved::Authority, Some(Failure::Io)))),
            (6, "failed: corruption".to_owned(), Some((Unresolved::Authority, None))),
        ]
    );
    for job in [held, invalid] {
        eventually("the handed-back job ended", || state(&f.engine, job) == JobState::Succeeded);
    }
    let attempts = stats(&f.engine).attempts;

    // Issue under the invalid authority is closed; the call already issued
    // still holds its permit; another generation's call is issued.
    ask_late.send(()).unwrap();
    assert_eq!(late_issue.recv_timeout(WAIT).unwrap(), Some(crate::jobs::IssueRefused::Unrecordable));
    assert_eq!(f.engine.summary().issuing, 1, "the call already issued is still issuing");
    let (_, ask_other, other_issue, release_other) =
        issuing(&f.engine, 7, "q3", "ffffffffffffffffffffffffffffffff", 32);
    ask_other.send(()).unwrap();
    assert_eq!(other_issue.recv_timeout(WAIT).unwrap(), None, "another generation is unaffected");
    for release in [release_issued, release_late, release_other] {
        release.send(()).unwrap();
    }

    // Later work is refused at once, a known outcome's recording included.
    f.engine.submit(8, "p8", Recording::work(8, &f.reports).into_work()).unwrap();
    assert_eq!(f.received.recv_timeout(WAIT).unwrap().outcome, "not attempted: Invalid(Corruption)");
    f.engine.submit(9, "p9", Keeping::work(9, true, Box::new(|_| None), &kept_tx)).unwrap();
    let refused = kept.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (refused.operation, refused.outcome.as_str(), refused.unrecorded.map(|unrecorded| unrecorded.unresolved)),
        (9, "not attempted: Invalid(Corruption)", Some(Unresolved::Authority))
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(stats(&f.engine).attempts, attempts, "nothing is attempted through the invalid store");

    let retired = f.engine.join();
    assert!(retired.settled() && retired.abandoned.is_empty(), "{retired:?}");
    assert!(!recorded(&f.path, 8));
    assert!(f.engine.owned_operations(GENERATION).is_empty());
    assert_eq!(f.engine.resources().in_use(Resource::DatabaseRequests), Need::default());
}

/// C1-R1-O1: a handed-over store that cannot be made prompt is closed and
/// the owner opens one of its own; that close's failure is reported, never
/// discarded, so the owner is not reported closed cleanly although its own
/// store later serves and closes without failure.
#[test]
fn a_refused_handover_whose_close_fails_is_never_reported_closed() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let mut startup = Store::open_expecting(&path, GENERATION).unwrap();
    startup.refuse_prompt(rusqlite::ffi::SQLITE_IOERR);
    startup.obstruct_close();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer_with(startup).unwrap();
    let (reports, received) = mpsc::channel();
    engine.submit(1, "a", Recording::work(1, &reports).into_work()).unwrap();
    assert_eq!(received.recv_timeout(WAIT).unwrap().outcome, "committed", "a store of its own serves");
    assert!(recorded(&path, 1));
    let retired = engine.join();
    assert!(retired.settled() && retired.writer_joined && retired.abandoned.is_empty(), "{retired:?}");
    assert!(!engine.writer_closed(), "the handed-over store's failed close is reported");
}

/// C1-R1-O1: the store an attempt finds under an invalid authority is closed
/// and never opened again; that close's failure is reported, never
/// discarded, so the owner, which holds no store at its end, is not reported
/// closed cleanly.
#[test]
fn a_store_closed_for_an_invalid_authority_reports_its_failed_close() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let startup = Store::open_expecting(&path, GENERATION).unwrap();
    startup.obstruct_close();
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer_with(startup).unwrap();
    let (kept_tx, kept) = mpsc::channel();
    let corruption: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_CORRUPT)));
    engine.submit(1, "p1", Keeping::work(1, true, corruption, &kept_tx)).unwrap();
    assert_eq!(kept.recv_timeout(WAIT).unwrap().outcome, "failed: corruption");
    let retired = engine.join();
    assert!(retired.settled() && retired.writer_joined && retired.abandoned.is_empty(), "{retired:?}");
    assert!(!engine.writer_closed(), "the invalid authority's store's failed close is reported");
}

/// The same paths with a store whose close succeeds: closure is confirmed.
#[test]
fn a_refused_handover_and_an_invalid_authority_close_cleanly_when_their_close_succeeds() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(EFFECTS_SQL));
    let mut startup = Store::open_expecting(&path, GENERATION).unwrap();
    startup.refuse_prompt(rusqlite::ffi::SQLITE_IOERR);
    let engine = Engine::new(limits(1)).unwrap();
    engine.start_writer_with(startup).unwrap();
    let (kept_tx, kept) = mpsc::channel();
    let corruption: Inject = Box::new(|_| Some(injected(rusqlite::ffi::SQLITE_CORRUPT)));
    engine.submit(1, "p1", Keeping::work(1, true, corruption, &kept_tx)).unwrap();
    assert_eq!(kept.recv_timeout(WAIT).unwrap().outcome, "failed: corruption");
    let retired = engine.join();
    assert!(retired.settled() && retired.writer_joined, "{retired:?}");
    assert!(engine.writer_closed());
}

/// A failed attempt's detail is written within its bound into the storage
/// of the request's previous fault, so a request held again and again needs
/// no new storage for it; its class and uncertainty never depend on the
/// text, which is cut at its bound and marked.
#[test]
fn a_held_requests_fault_detail_reuses_its_storage_within_its_bound() {
    let long = PersistenceError::Conflict("x".repeat(4 * FAULT_DETAIL_BYTES));
    let first = fault(&long, true, None);
    assert!(first.uncertain);
    assert_eq!(first.class, long.class());
    assert!(first.detail.len() <= FAULT_DETAIL_BYTES && first.detail.ends_with("..."), "{}", first.detail.len());
    let (buffer, capacity) = (first.detail.as_ptr(), first.detail.capacity());
    let short = PersistenceError::Conflict("busy".to_owned());
    let again = fault(&short, false, Some(first.detail));
    assert_eq!((again.detail.as_ptr(), again.detail.capacity()), (buffer, capacity), "reused in place");
    assert_eq!(again.detail, short.to_string());
    assert!(!again.uncertain);
}

/// A continuation that records the preparation and a large intent of its
/// operation through the session's write owner, then holds that write
/// transaction open, every item inserted and nothing committed, until
/// `release` lets it commit: a representative large write attempt, entered
/// deterministically (`inside`).
struct Intending {
    operation: u8,
    items: Vec<crate::durable::ItemSpec>,
    inside: Sender<()>,
    release: std::sync::Mutex<Receiver<()>>,
    authority: Option<Authority>,
    reports: Sender<Report>,
}

impl Continuation for Intending {
    fn kind(&self) -> &'static str {
        "intending"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: Some(operation_id(self.operation).as_str().into()),
            phase: "preparing",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let owned = execution.own(GENERATION, operation_id(self.operation).as_str()).unwrap();
                self.authority = Some(owned.into_authority());
                let reservation = execution
                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                    .unwrap();
                Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
            }
            Completion::Written(written) => {
                let units = written.reservation.holds(Resource::DatabaseRequests).count;
                let (outcome, decision) = match written.outcome {
                    WriteOutcome::Committed(decision) => ("committed".to_owned(), decision.take::<&'static str>()),
                    other => (outcome_name(&other), None),
                };
                let request = written.request;
                self.reports
                    .send(Report { operation: self.operation, request, outcome, units, decision })
                    .unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = operation_id(self.operation);
        if write.operation(&id)?.is_none() {
            write.insert_operation(&NewOperation {
                id: id.clone(),
                label: "Archive".to_owned(),
                project_id: Some(7),
                root_label: "projects".to_owned(),
                private_dir: format!("op-{:032x}", self.operation),
                registration_context: Some("c".repeat(crate::generated::MAX_OPERATION_CONTEXT_BYTES)),
            })?;
        }
        crate::durable::record_intent(write, &id, &self.items)?;
        let _ = self.inside.send(());
        let _ = self.release.lock().unwrap().recv_timeout(WAIT);
        Ok(Decision::new("intended"))
    }
}

/// D1: while a large intent's write transaction is in progress, reads see
/// none of it and are not held up, the job table answers, and an eligible
/// job runs on the only execution worker; an unrelated write waits, accepted
/// and unattempted, only until that transaction's boundary, then commits.
#[test]
fn a_large_intent_in_progress_holds_up_only_the_next_write() {
    let f = fixture(1);
    let items = (0..400)
        .map(|index| crate::durable::ItemSpec {
            effect: crate::persistence::records::Effect::Publish,
            path: format!("out/{index}.zip"),
            source_path: None,
            registration_context: Some(format!("{index:05}{}", "c".repeat(crate::generated::MAX_OUTPUT_CONTEXT_BYTES - 5))),
        })
        .collect();
    let (inside_tx, inside) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let large = f
        .engine
        .submit(
            1,
            "a",
            Work::Continuation(Box::new(Intending {
                operation: 1,
                items,
                inside: inside_tx,
                release: std::sync::Mutex::new(release_rx),
                authority: None,
                reports: f.reports.clone(),
            })),
        )
        .unwrap()
        .id;
    inside.recv_timeout(WAIT).unwrap();

    let reader = Store::open_reader(&f.path, GENERATION).unwrap();
    let seen = reader.read(|store| (store.operation(&operation_id(1)).unwrap(), store.items(&operation_id(1)).unwrap().len())).unwrap();
    assert_eq!(seen, (None, 0), "nothing uncommitted is visible");
    assert_eq!(state(&f.engine, large), JobState::Running);
    let (other, started, release_other) = occupying(&f.engine, 2, "b");
    started.recv_timeout(WAIT).unwrap();
    drop(release_other);
    eventually("the eligible job settled", || state(&f.engine, other) == JobState::Succeeded);

    let queued = f.engine.submit(3, "c", Recording::work(2, &f.reports).into_work()).unwrap().id;
    eventually("the unrelated write is accepted", || {
        f.engine.status(queued).unwrap().write == Some(crate::jobs::WriteView::Accepted)
    });
    assert!(f.received.try_recv().is_err());
    assert!(!recorded(&f.path, 2));

    release.send(()).unwrap();
    let first = f.received.recv_timeout(WAIT).unwrap();
    let second = f.received.recv_timeout(WAIT).unwrap();
    assert_eq!((first.operation, first.outcome.as_str(), first.decision), (1, "committed", Some("intended")));
    assert_eq!((second.operation, second.outcome.as_str(), second.decision), (2, "committed", Some("inserted")));
    let recorded_intent = reader
        .read(|store| (store.operation(&operation_id(1)).unwrap().map(|record| record.phase), store.items(&operation_id(1)).unwrap().len()))
        .unwrap();
    assert_eq!(recorded_intent, (Some(crate::persistence::records::Phase::Executing), 400));
    eventually("both jobs settled", || {
        state(&f.engine, large) == JobState::Succeeded && state(&f.engine, queued) == JobState::Succeeded
    });
    drop(reader);
    assert!(f.engine.join().settled());
}

/// Where a [`Stopping`] write attempt waits inside its transaction.
#[derive(Clone, Copy, Debug)]
enum Pause {
    /// Half way through the substantial loop of `Write::insert_plan`, while
    /// recording a large intent: between two items, no statement running
    /// (signals "inside").
    Plan,
    /// First between statements ("between"), then inside a statement that
    /// SQLite executes ("inside"), with no cooperative check in between.
    Statement,
    /// Inside the first row of an expensive statement of [`SQL_ROWS`] rows
    /// ("inside"), which goes on executing once let go; each row counts as
    /// consumed.
    Sql,
}

const PLAN_ITEMS: usize = 400;
const SQL_ROWS: i64 = 1_000_000;

/// A continuation whose write records its operation and then waits inside
/// its transaction where `pause` says, for each of `gates` in turn.
struct Stopping {
    operation: u8,
    class: WriteClass,
    pause: Pause,
    paths: Vec<String>,
    signals: Sender<&'static str>,
    gates: std::sync::Mutex<VecDeque<Receiver<()>>>,
    /// The planned items the insertion loop has taken so far, or the rows
    /// the expensive statement has produced.
    consumed: Arc<AtomicUsize>,
    /// Whether the write leaves a statement of its connection unfinalized,
    /// so that the connection's close fails.
    obstruct: bool,
    authority: Option<Authority>,
    reports: Sender<Stopped>,
}

#[derive(Debug)]
struct Stopped {
    outcome: String,
    disposition: Disposition,
    class: Option<Failure>,
    detail: String,
    consumed: usize,
}

impl Stopping {
    /// The work, the receiver of the signals it sends where it pauses, and
    /// the gates that let it go on, in order.
    fn work(operation: u8, class: WriteClass, pause: Pause, reports: &Sender<Stopped>) -> (Work, Receiver<&'static str>, Vec<Sender<()>>) {
        Stopping::work_with(operation, class, pause, false, reports)
    }

    fn work_with(
        operation: u8,
        class: WriteClass,
        pause: Pause,
        obstruct: bool,
        reports: &Sender<Stopped>,
    ) -> (Work, Receiver<&'static str>, Vec<Sender<()>>) {
        let (signals, signalled) = mpsc::channel();
        let (opens, gates): (Vec<_>, VecDeque<_>) = (0..2).map(|_| mpsc::channel()).unzip();
        let work = Work::Continuation(Box::new(Stopping {
            operation,
            class,
            pause,
            paths: (0..PLAN_ITEMS).map(|index| format!("out/{index}.zip")).collect(),
            signals,
            gates: std::sync::Mutex::new(gates),
            consumed: Arc::new(AtomicUsize::new(0)),
            obstruct,
            authority: None,
            reports: reports.clone(),
        }));
        (work, signalled, opens)
    }

    fn gate(&self) -> Receiver<()> {
        self.gates.lock().unwrap().pop_front().unwrap()
    }
}

impl Continuation for Stopping {
    fn kind(&self) -> &'static str {
        "stopping"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(GENERATION.into()),
            operation: Some(operation_id(self.operation).as_str().into()),
            phase: "preparing",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let owned = execution.own(GENERATION, operation_id(self.operation).as_str()).unwrap();
                self.authority = Some(owned.into_authority());
                let reservation = execution
                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                    .unwrap();
                let class = self.class;
                Next::Await(self, Wait::Write { class, reservation })
            }
            Completion::Written(written) => {
                let disposition = written.disposition();
                let (class, detail) = match &written.outcome {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => (Some(fault.class), fault.detail.clone()),
                    _ => (None, String::new()),
                };
                let outcome = outcome_name(&written.outcome);
                let consumed = self.consumed.load(Ordering::Relaxed);
                self.reports.send(Stopped { outcome, disposition, class, detail, consumed }).unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }

    fn write(&self, write: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = operation_id(self.operation);
        write.insert_operation(&NewOperation {
            id: id.clone(),
            label: "Archive".to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: format!("op-{:032x}", self.operation),
            registration_context: None,
        })?;
        if self.obstruct {
            std::mem::forget(write.connection().prepare("SELECT 1")?);
        }
        match self.pause {
            Pause::Plan => {
                let gate = self.gate();
                let planned = self.paths.iter().enumerate().map(|(index, path)| {
                    self.consumed.fetch_add(1, Ordering::Relaxed);
                    if index == PLAN_ITEMS / 2 {
                        let _ = self.signals.send("inside");
                        let _ = gate.recv_timeout(WAIT);
                    }
                    crate::persistence::records::PlannedItem {
                        effect: crate::persistence::records::Effect::Publish,
                        path,
                        source_path: None,
                        registration_context: None,
                    }
                });
                write.insert_plan(&id, planned)?;
                write.advance(&id, crate::persistence::records::Phase::Preparing, crate::persistence::records::Phase::Executing)?;
            }
            Pause::Statement => {
                let between = self.gate();
                let inside = self.gate();
                let signals = self.signals.clone();
                write
                    .connection()
                    .create_scalar_function("pause", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
                        let x: i64 = ctx.get(0)?;
                        if x == 1 {
                            let _ = signals.send("inside");
                            let _ = inside.recv_timeout(WAIT);
                        }
                        Ok(x)
                    })?;
                let _ = self.signals.send("between");
                let _ = between.recv_timeout(WAIT);
                write.connection().query_row(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3)
                     SELECT sum(pause(x)) FROM c",
                    [],
                    |row| row.get::<_, i64>(0),
                )?;
            }
            Pause::Sql => {
                let inside = self.gate();
                let signals = self.signals.clone();
                let rows = Arc::clone(&self.consumed);
                write
                    .connection()
                    .create_scalar_function("row", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
                        let x: i64 = ctx.get(0)?;
                        rows.fetch_add(1, Ordering::Relaxed);
                        if x == 1 {
                            let _ = signals.send("inside");
                            let _ = inside.recv_timeout(WAIT);
                        }
                        Ok(x)
                    })?;
                write.connection().query_row(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ?1)
                     SELECT sum(row(x)) FROM c",
                    [SQL_ROWS],
                    |row| row.get::<_, i64>(0),
                )?;
            }
        }
        Ok(Decision::new("planned"))
    }
}

fn plan_rows(path: &Path, n: u8) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM native_operation_items WHERE operation_id = ?1",
            [operation_id(n).as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Retirement beginning interrupts no attempt. An ordinary attempt
/// held before it began, and a settlement attempt alike, go on through the
/// drain half way through a large intent, and commit it whole.
#[test]
fn retirement_interrupts_no_attempt_before_its_drain_ends() {
    for class in [WriteClass::Ordinary, WriteClass::Settlement] {
        let f = fixture(2);
        let (reports, received) = mpsc::channel();
        let (work, signalled, opens) = Stopping::work(1, class, Pause::Plan, &reports);
        let id = f.engine.submit(1, "a", work).unwrap().id;
        assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "inside");
        f.engine.shutdown_within(Duration::from_secs(30));
        assert_eq!((stats(&f.engine).interrupted, stats(&f.engine).interrupts), (0, 0));
        assert_eq!(state(&f.engine, id), JobState::Running);
        opens[0].send(()).unwrap();
        let stopped = received.recv_timeout(WAIT).unwrap();
        assert_eq!((stopped.outcome.as_str(), stopped.disposition), ("committed", Disposition::Committed), "{class:?}");
        assert!(f.engine.join().complete());
        assert_eq!((recorded(&f.path, 1), plan_rows(&f.path, 1)), (true, PLAN_ITEMS as i64));
        assert_eq!(stats(&f.engine).interrupted, 0);
    }
}

/// Once the drain ends, the attempt under way half way through
/// a large intent's insertion loop is asked to stop, through the engine's
/// drain-expiry transition while a worker is still running, or through the
/// wait for the write owner once none is. It observes the request at its
/// next item, its transaction is rolled back whole, it is ended unsettled,
/// known not applied, never attempted again, and reported abandoned with its
/// interruption; the owner ends within the deadline. While it was asked,
/// reads and the job table answered.
#[test]
fn the_drain_end_interrupts_a_large_intent_in_progress_and_rolls_it_back() {
    for occupied in [false, true] {
        let f = fixture(2);
        let (reports, received) = mpsc::channel();
        let (work, signalled, opens) = Stopping::work(1, WriteClass::Ordinary, Pause::Plan, &reports);
        let id = f.engine.submit(1, "a", work).unwrap().id;
        assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "inside");
        let occupying = occupied.then(|| {
            let (other, started, release) = occupying(&f.engine, 2, "b");
            started.recv_timeout(WAIT).unwrap();
            (other, release)
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let retired = std::thread::scope(|scope| {
            let joiner = scope.spawn(|| f.engine.join_by(deadline));
            eventually("the attempt is asked to stop", || stats(&f.engine).interrupted == 1);
            // A worker still runs, so the engine's transition asked: its
            // wait for the write owner begins only once no worker runs.
            if let Some((other, _)) = &occupying {
                assert_eq!(state(&f.engine, *other), JobState::Running);
            }
            assert_eq!(state(&f.engine, id), JobState::Running);
            let reader = Store::open_reader(&f.path, GENERATION).unwrap();
            assert_eq!(reader.read(|store| store.operation(&operation_id(1)).unwrap()).unwrap(), None);
            opens[0].send(()).unwrap();
            drop(occupying);
            joiner.join().unwrap()
        });
        let stopped = received.recv_timeout(WAIT).unwrap();
        assert_eq!(
            (stopped.outcome.as_str(), stopped.disposition, stopped.class),
            ("unsettled", Disposition::NotApplied(Some(Failure::Interrupted)), Some(Failure::Interrupted)),
            "occupied: {occupied}"
        );
        assert_eq!(stopped.consumed, PLAN_ITEMS / 2 + 1, "the insertion loop stopped at its next item");
        assert!(retired.writer_joined && retired.workers_joined, "{retired:?}");
        assert_eq!(retired.abandoned.len(), 1);
        let abandoned = &retired.abandoned[0];
        assert_eq!(
            (abandoned.job, abandoned.last, abandoned.uncertain, abandoned.outcome),
            (id, Some(Failure::Interrupted), false, false)
        );
        assert!(f.engine.writer_closed());
        assert_eq!((recorded(&f.path, 1), plan_rows(&f.path, 1)), (false, 0), "rolled back whole");
        let stats = stats(&f.engine);
        assert_eq!((stats.attempts, stats.committed, stats.interrupted), (1, 0, 1), "never attempted again");
        // The drain had ended when the interruption failed the attempt: the
        // store was kept for the final close, never closed to be reopened,
        // and no store was opened after the first.
        assert_eq!((stats.reopens, stats.open_attempts), (0, 1), "occupied: {occupied}");
        assert!(f.engine.owned_operations(GENERATION).is_empty());
        assert_eq!(f.engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    }
}

/// While the retirement's client stays connected (`Engine::shutdown_within`)
/// and joins nothing, the attempt under way observes the drain's end
/// itself: half way through a large intent's insertion loop, at its next
/// item, and inside an expensive statement, through SQLite's progress
/// handler, after a few rows. Nobody asked it (no interruption requested or
/// sent), and through the drain it was not stopped. Its transaction is
/// rolled back whole and it is ended unsettled, never attempted again.
/// Another worker still runs, so the owner keeps serving: the interrupted
/// store is neither closed to be reopened nor replaced by a store opened
/// after the drain, and is closed at the end, reporting a close that fails.
#[test]
fn a_connected_retirement_ends_the_attempt_under_way_at_its_drain_end_without_a_join() {
    for (pause, obstruct) in [(Pause::Plan, false), (Pause::Sql, true)] {
        let f = fixture(2);
        let (reports, received) = mpsc::channel();
        let (work, signalled, opens) = Stopping::work_with(1, WriteClass::Ordinary, pause, obstruct, &reports);
        let id = f.engine.submit(1, "a", work).unwrap().id;
        assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "inside");
        let (other, started, release) = occupying(&f.engine, 2, "b");
        started.recv_timeout(WAIT).unwrap();
        let opened = stats(&f.engine).open_attempts;
        f.engine.shutdown_within(Duration::from_secs(2));
        let drain = f.engine.shared.lock().retirement.unwrap().drain;
        assert_eq!((stats(&f.engine).interrupted, stats(&f.engine).interrupts), (0, 0), "{pause:?}");
        assert_eq!(state(&f.engine, id), JobState::Running);
        eventually("the drain has ended", || Instant::now() >= drain);
        opens[0].send(()).unwrap();
        let stopped = received.recv_timeout(WAIT).unwrap();
        assert_eq!(
            (stopped.outcome.as_str(), stopped.disposition, stopped.class),
            ("unsettled", Disposition::NotApplied(Some(Failure::Interrupted)), Some(Failure::Interrupted)),
            "{pause:?}"
        );
        match pause {
            Pause::Plan => assert_eq!(stopped.consumed, PLAN_ITEMS / 2 + 1, "stopped at the loop's next item"),
            _ => {
                assert!(stopped.consumed < 10_000, "stopped inside the statement after {} rows", stopped.consumed);
                assert_eq!(stopped.detail, "sqlite: interrupted", "SQLite's own interruption, not the flag's");
            }
        }
        let s = stats(&f.engine);
        assert_eq!(
            (s.attempts, s.committed, s.interrupted, s.interrupts, s.reopens, s.open_attempts),
            (1, 0, 0, 0, 0, opened),
            "{pause:?}: observed, not asked; nothing reopened"
        );
        assert_eq!(state(&f.engine, other), JobState::Running);
        assert_eq!((recorded(&f.path, 1), plan_rows(&f.path, 1)), (false, 0), "rolled back whole");
        drop(release);
        let retired = f.engine.join_by(f.engine.retirement_deadline().unwrap());
        assert!(retired.writer_joined && retired.workers_joined, "{pause:?}: {retired:?}");
        assert_eq!(retired.abandoned.len(), 1);
        assert_eq!(retired.abandoned[0].last, Some(Failure::Interrupted));
        assert_eq!(stats(&f.engine).open_attempts, opened, "no store opened after the drain");
        assert_eq!(f.engine.writer_closed(), !obstruct, "{pause:?}: the final close reports its failure");
    }
}

/// A retirement that begins with its drain already ended, connected with a
/// zero budget or retiring with a deadline already passed, asks the attempt
/// under way to stop at once. So does a join begun after the deadline, at
/// each of its three steps: its retirement, the engine's drain-expiry
/// transition and the wait for the write owner, which begins after the
/// deadline too. Each sends a request without waiting, and none reports the
/// owner joined, or the retirement complete, while the attempt still runs.
/// Let go, the attempt observes the stop at its next item and is ended
/// unsettled; the session then retires.
#[test]
fn a_retirement_entered_after_its_drain_still_asks_the_attempt_under_way_to_stop() {
    let f = fixture(1);
    let (reports, received) = mpsc::channel();
    let (work, signalled, opens) = Stopping::work(1, WriteClass::Settlement, Pause::Plan, &reports);
    let id = f.engine.submit(1, "a", work).unwrap().id;
    assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "inside");
    f.engine.shutdown_within(Duration::ZERO);
    assert_eq!((stats(&f.engine).interrupted, stats(&f.engine).interrupts), (1, 1), "a zero budget");
    f.engine.retire_by(Instant::now());
    assert_eq!(stats(&f.engine).interrupts, 2, "retiring after the deadline");
    let retired = f.engine.join_by(Instant::now());
    assert!(!retired.writer_joined && !retired.complete(), "{retired:?}");
    assert_eq!(stats(&f.engine).interrupts, 5, "the late join's retirement, transition and wait for the owner");
    assert_eq!(state(&f.engine, id), JobState::Running);
    opens[0].send(()).unwrap();
    let stopped = received.recv_timeout(WAIT).unwrap();
    assert_eq!((stopped.outcome.as_str(), stopped.class), ("unsettled", Some(Failure::Interrupted)));
    assert_eq!(stopped.consumed, PLAN_ITEMS / 2 + 1);
    eventually("the session retires", || {
        let retired = f.engine.join_by(Instant::now());
        retired.workers_joined && retired.writer_joined
    });
    assert!(f.engine.writer_closed());
    let s = stats(&f.engine);
    assert_eq!((s.attempts, s.interrupted, s.reopens, s.open_attempts), (1, 1, 0, 1));
    assert!(!recorded(&f.path, 1));
}

/// SQLite's own interruption reaches a statement the attempt
/// executes. The request reaches the attempt between statements, where
/// SQLite discards it; the attempt then enters a statement with no
/// cooperative check before it, and the renewed request interrupts that
/// statement: it fails with SQLite's own interruption, and the transaction
/// is rolled back.
#[test]
fn a_renewed_sqlite_interruption_reaches_a_statement_entered_after_the_request() {
    let f = fixture(1);
    let (reports, received) = mpsc::channel();
    let (work, signalled, opens) = Stopping::work(1, WriteClass::Settlement, Pause::Statement, &reports);
    f.engine.submit(1, "a", work).unwrap();
    assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "between");
    let deadline = Instant::now() + Duration::from_secs(2);
    let retired = std::thread::scope(|scope| {
        let joiner = scope.spawn(|| f.engine.join_by(deadline));
        eventually("the attempt is asked to stop", || stats(&f.engine).interrupted == 1);
        opens[0].send(()).unwrap();
        assert_eq!(signalled.recv_timeout(WAIT).unwrap(), "inside");
        let asked = stats(&f.engine).interrupts;
        eventually("the interruption is renewed inside the statement", || stats(&f.engine).interrupts > asked);
        opens[1].send(()).unwrap();
        joiner.join().unwrap()
    });
    let stopped = received.recv_timeout(WAIT).unwrap();
    assert_eq!((stopped.outcome.as_str(), stopped.class), ("unsettled", Some(Failure::Interrupted)));
    assert_eq!(stopped.detail, "sqlite: interrupted", "SQLite's own interruption, not the flag's");
    assert!(retired.writer_joined, "{retired:?}");
    assert_eq!(retired.abandoned[0].last, Some(Failure::Interrupted));
    assert!(!recorded(&f.path, 1));
}
