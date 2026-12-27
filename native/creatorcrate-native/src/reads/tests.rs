use std::sync::mpsc;

pub(super) mod paged;

use serde_json::json;

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::resources::{BACKUP_CACHE_BYTES, Capacities, READS_BYTES};
use crate::persistence::tests::{GENERATION, database};
use crate::persistence::Failure;

const SCHEMA: &str = include_str!("../../schema/effects.sql");
const WAIT: Duration = Duration::from_secs(30);

struct Fixture {
    _scratch: Scratch,
    db: PathBuf,
    ledger: Arc<Ledger>,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let db = database(&scratch, "app.db", Some(SCHEMA));
        let ledger = Arc::new(Ledger::new(Capacities::provisional(100, 60_000, 1700, 1, 0), || {}));
        Fixture {
            _scratch: scratch,
            db,
            ledger,
        }
    }

    fn reads(&self) -> Reads {
        Reads::start(&self.db, GENERATION, Arc::clone(&self.ledger)).unwrap()
    }

    /// What the service's reads hold, beside its fixed table.
    fn in_use(&self) -> Need {
        let held = self.ledger.in_use(Resource::Reads);
        Need::new(held.count, held.bytes.saturating_sub(SNAPSHOT_TABLE_BYTES))
    }
}

/// A read answering with the generation its snapshot confirmed.
fn generation() -> Read {
    Box::new(|store: &Store| Ok(json!({ "generation": store.generation() })))
}

/// A read that waits until `release` is sent (or dropped) before answering.
fn blocked(started: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> Read {
    Box::new(move |_store: &Store| {
        started.send(()).unwrap();
        let _ = release.recv();
        Ok(json!("released"))
    })
}

fn completed(reads: &Reads, id: u64) -> View {
    let deadline = Instant::now() + WAIT;
    loop {
        let view = reads.query(id).unwrap();
        if view != View::Pending {
            return view;
        }
        assert!(Instant::now() < deadline, "read {id} never completed");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_read_is_accepted_at_once_then_completed_and_released_with_its_reservation() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let id = reads.submit("read_failed", generation()).unwrap();
    assert_eq!(fx.in_use(), Need::new(1, READ_RESULT_BYTES));
    assert_eq!(
        completed(&reads, id),
        View::Completed(json!({ "generation": GENERATION }))
    );
    // The result stays until released, and is reported again meanwhile.
    assert_eq!(
        reads.query(id).unwrap(),
        View::Completed(json!({ "generation": GENERATION }))
    );
    reads.release(id).unwrap();
    assert_eq!(fx.in_use(), Need::default());
    assert_eq!(reads.query(id), Err(Unknown { expired: true }));
    assert_eq!(reads.release(id), Err(Unknown { expired: true }));
    assert_eq!(reads.query(99), Err(Unknown { expired: false }));
    assert_eq!(reads.query(0), Err(Unknown { expired: false }));
    reads.join();
}

#[test]
fn a_blocked_read_holds_up_neither_other_reads_nor_queries_and_capacity_refuses_at_once() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let (started_tx, started) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let slow = reads.submit("read_failed", blocked(started_tx, release)).unwrap();
    started.recv_timeout(WAIT).unwrap();
    // The other thread serves later reads while the first waits.
    let quick = reads.submit("read_failed", generation()).unwrap();
    assert!(matches!(completed(&reads, quick), View::Completed(_)));
    assert_eq!(reads.query(slow).unwrap(), View::Pending);
    reads.release(quick).unwrap();
    // Every unit is accepted at once; the next read is refused at once,
    // before anything is allocated for it.
    let mut accepted = vec![slow];
    while accepted.len() < READS {
        accepted.push(reads.submit("read_failed", generation()).unwrap());
    }
    let started_at = Instant::now();
    assert_eq!(
        reads.submit("read_failed", generation()).map(|_| ()),
        Err(Refused::Capacity)
    );
    assert!(started_at.elapsed() < Duration::from_secs(1));
    assert_eq!(fx.in_use(), Need::new(READS, READS as u64 * READ_RESULT_BYTES));
    release_tx.send(()).unwrap();
    for id in accepted {
        assert!(matches!(completed(&reads, id), View::Completed(_)));
        reads.release(id).unwrap();
    }
    assert_eq!(fx.in_use(), Need::default());
    reads.join();
}

#[test]
fn a_read_released_while_served_keeps_its_reservation_until_it_is_done() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let (started_tx, started) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let id = reads.submit("read_failed", blocked(started_tx, release)).unwrap();
    started.recv_timeout(WAIT).unwrap();
    reads.release(id).unwrap();
    assert_eq!(reads.query(id), Err(Unknown { expired: true }));
    // Its thread still serves it.
    assert_eq!(fx.in_use(), Need::new(1, READ_RESULT_BYTES));
    release_tx.send(()).unwrap();
    assert!(reads.wait_idle(WAIT));
    assert_eq!(fx.in_use(), Need::default());
    reads.join();
}

#[test]
fn reads_fail_without_reporting_another_generation_and_never_write() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let first = reads.submit("read_failed", generation()).unwrap();
    assert!(matches!(completed(&reads, first), View::Completed(_)));
    // A replacement database of another generation at the same path: the
    // open connection's next snapshot is refused, never read.
    rusqlite::Connection::open(&fx.db)
        .unwrap()
        .execute(
            "UPDATE app_meta SET value = 'fedcba9876543210fedcba9876543210'
             WHERE key = 'creation_operation_generation'",
            [],
        )
        .unwrap();
    let second = reads.submit("read_failed", generation()).unwrap();
    let View::Failed(code, message) = completed(&reads, second) else {
        panic!("a read of another generation answered");
    };
    assert_eq!(code, "read_failed");
    assert!(message.contains("generation"), "{message}");
    // Reopened for the next read, which the generation check refuses again.
    let third = reads.submit("read_failed", generation()).unwrap();
    assert!(matches!(completed(&reads, third), View::Failed("read_failed", _)));
    reads.join();

    // A reader connection is read-only: SQLite refuses its writes with
    // SQLITE_READONLY, a persistent configuration failure.
    let scratch = Scratch::new();
    let db = database(&scratch, "app.db", Some(SCHEMA));
    let mut reader = Store::open_reader(&db, GENERATION).unwrap();
    let refused = reader.bind_workspace("projects").unwrap_err();
    assert_eq!(refused.class(), Failure::ReadOnly, "{refused}");
    assert!(!refused.class().recoverable());
    reader.close().unwrap();
}

#[test]
fn a_failing_or_oversized_read_fails_alone() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let refused = reads
        .submit(
            "read_failed",
            Box::new(|_: &Store| Err(("recovery_refused", "not now".to_owned()))),
        )
        .unwrap();
    assert_eq!(
        completed(&reads, refused),
        View::Failed("recovery_refused", "not now".to_owned())
    );
    let oversized = reads
        .submit(
            "read_failed",
            Box::new(|_: &Store| Ok(json!("x".repeat(READ_RESULT_BYTES as usize)))),
        )
        .unwrap();
    assert!(matches!(completed(&reads, oversized), View::Failed("read_failed", _)));
    let panicked = reads
        .submit("read_failed", Box::new(|_: &Store| panic!("a failing read")))
        .unwrap();
    assert!(matches!(completed(&reads, panicked), View::Failed("read_failed", _)));
    let after = reads.submit("read_failed", generation()).unwrap();
    assert!(matches!(completed(&reads, after), View::Completed(_)));
    reads.join();
}

#[test]
fn retirement_ends_queued_reads_refuses_new_ones_and_closes_every_connection() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let mut gates = Vec::new();
    let mut blocked_ids = Vec::new();
    for _ in 0..READ_THREADS {
        let (started_tx, started) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        blocked_ids.push(reads.submit("read_failed", blocked(started_tx, release)).unwrap());
        started.recv_timeout(WAIT).unwrap();
        gates.push(release_tx);
    }
    let queued = reads.submit("read_failed", generation()).unwrap();
    reads.retire();
    assert_eq!(
        reads.submit("read_failed", generation()).map(|_| ()),
        Err(Refused::Retired)
    );
    assert!(matches!(reads.query(queued).unwrap(), View::Failed("read_unavailable", _)));
    for gate in gates {
        gate.send(()).unwrap();
    }
    reads.join();
    for id in blocked_ids {
        assert_eq!(reads.query(id).unwrap(), View::Completed(json!("released")));
    }
}

/// AR-04: joining is bounded by the retirement's deadline. A read still
/// served at the deadline is reported, never assumed ended: `join_by`
/// returns without its thread and the service is not reported closed; once
/// it ends, the service closes cleanly.
#[test]
fn joining_returns_at_the_deadline_and_never_assumes_a_served_read_ended() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let (started_tx, started) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    reads.submit("read_failed", blocked(started_tx, release)).unwrap();
    started.recv_timeout(WAIT).unwrap();
    reads.retire();
    reads.retire();
    let began = Instant::now();
    assert!(!reads.join_by(began + Duration::from_millis(200)));
    assert!(began.elapsed() < Duration::from_millis(600), "{:?}", began.elapsed());
    assert!(!reads.closed_cleanly());
    release_tx.send(()).unwrap();
    assert!(reads.join_by(Instant::now() + WAIT));
    assert!(reads.closed_cleanly());
}

/// WP3A-R1 F5: a read connection whose close fails is reported, and the
/// service is never reported closed cleanly after it.
#[test]
fn a_read_connection_that_does_not_close_is_never_reported_closed_cleanly() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let id = reads
        .submit(
            "read_failed",
            Box::new(|store: &Store| {
                store.obstruct_close();
                Ok(json!("read"))
            }),
        )
        .unwrap();
    assert_eq!(completed(&reads, id), View::Completed(json!("read")));
    reads.retire();
    assert!(reads.join_by(Instant::now() + WAIT));
    assert!(!reads.closed_cleanly());
}

/// A failed read's message is bounded, at a character boundary, so its
/// answer always fits the reply that delivers it.
#[test]
fn a_failed_read_keeps_a_bounded_message() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let id = reads
        .submit(
            "read_failed",
            Box::new(|_: &Store| Err(("recovery_refused", "é".repeat(MAX_ERROR_BYTES)))),
        )
        .unwrap();
    let View::Failed("recovery_refused", message) = completed(&reads, id) else {
        panic!("the read did not fail as refused");
    };
    assert!(message.len() <= MAX_ERROR_BYTES && message.ends_with("..."), "{}", message.len());
    reads.retire();
    assert!(reads.join_by(Instant::now() + WAIT));
    assert!(reads.closed_cleanly());
}

#[test]
fn an_unreleased_result_expires() {
    let fx = Fixture::new();
    let reads = Reads::with_test_retention(&fx.db, GENERATION, Arc::clone(&fx.ledger), Duration::ZERO);
    let id = reads.submit("read_failed", generation()).unwrap();
    assert!(reads.wait_idle(WAIT));
    assert_eq!(reads.query(id), Err(Unknown { expired: true }));
    assert_eq!(fx.in_use(), Need::default());
    reads.join();
}
