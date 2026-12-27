//! Paged reads: their capacity, their one snapshot, their pages and every
//! way their storage ends.

use std::sync::Barrier;

use super::snapshot::{CEILING_BYTES, Item};
use super::*;

/// A paged read of `rows` records that waits for `gate` twice, inside its
/// transaction, when given one: once begun, and before it finishes.
fn records(rows: i64, gate: Option<Arc<Barrier>>) -> PagedRead {
    Box::new(move |_store, out| {
        if let Some(gate) = &gate {
            gate.wait();
            gate.wait();
        }
        for row in 0..rows {
            out.record(1, &[row.into(), Item::Text("some text of this row")])?;
        }
        Ok(())
    })
}

fn oversized() -> PagedRead {
    Box::new(|_store, out| {
        let text = "x".repeat(60_000);
        loop {
            out.record(1, &[Item::Text(&text)])?;
        }
    })
}

fn bytes_of(view: &View) -> u64 {
    let View::Completed(value) = view else { panic!("{view:?}") };
    assert_eq!(value["delivery"], "paged");
    assert_eq!(value["format"], SNAPSHOT_FORMAT);
    value["bytes"].as_u64().unwrap()
}

/// Takes every page of read `id` in order.
fn delivered(reads: &Reads, id: u64, bytes: u64) -> Vec<u8> {
    let mut taken = Vec::new();
    while (taken.len() as u64) < bytes {
        let offset = taken.len() as u64;
        let next = reads
            .page_with(id, offset, |page| {
                taken.extend_from_slice(page.records);
                page.next
            })
            .unwrap();
        assert_eq!(next, taken.len() as u64);
    }
    taken
}

const PAGED: Need = Need::new(1, PAGED_READ_BYTES);

#[test]
fn a_complete_result_is_delivered_in_order_once_and_only_to_its_next_page() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let id = reads.submit_paged("read_failed", records(9_000, None)).unwrap();
    assert_eq!(fx.in_use(), PAGED);
    assert_eq!(reads.page_with(99, 0, |_| ()), Err(PageRefused::Unknown(Unknown { expired: false })));
    let bytes = bytes_of(&completed(&reads, id));
    for offset in [1, bytes, u64::MAX] {
        assert_eq!(reads.page_with(id, offset, |_| ()), Err(PageRefused::Invalid), "{offset}");
    }
    let taken = delivered(&reads, id, bytes);
    assert_eq!(taken.iter().filter(|byte| **byte == b'\n').count(), 9_000);
    assert!(taken.starts_with(b"[1,0,\"") && taken.ends_with(b"]\n"));
    // Neither a page already taken nor one past the end is delivered.
    for offset in [0, bytes] {
        assert_eq!(reads.page_with(id, offset, |_| ()), Err(PageRefused::Invalid));
    }
    // Completion is not release: the storage stays the read's until then.
    assert_eq!(fx.in_use(), PAGED);
    reads.release(id).unwrap();
    assert_eq!(fx.in_use(), Need::default());
    assert_eq!(reads.page_with(id, 0, |_| ()), Err(PageRefused::Unknown(Unknown { expired: true })));
    // A read answered in one reply has no pages.
    let small = reads.submit("read_failed", generation()).unwrap();
    completed(&reads, small);
    assert_eq!(reads.page_with(small, 0, |_| ()), Err(PageRefused::Invalid));
    reads.join();
}

/// Every statement of a paged read sees the database as its first one did,
/// although another connection commits between them, and its delivery after
/// the transaction closed is unchanged by later commits.
#[test]
fn a_paged_read_is_one_snapshot_whatever_commits_meanwhile() {
    let fx = Fixture::new();
    let writer = rusqlite::Connection::open(&fx.db).unwrap();
    writer.execute_batch("CREATE TABLE item (n INTEGER); INSERT INTO item VALUES (1), (2), (3);").unwrap();
    let reads = fx.reads();
    let gate = Arc::new(Barrier::new(2));
    let inside = Arc::clone(&gate);
    let id = reads
        .submit_paged(
            "read_failed",
            Box::new(move |store, out| {
                let count = |store: &Store| store.sum_for_test("SELECT COUNT(*) FROM item");
                out.record(1, &[count(store).into()])?;
                inside.wait();
                inside.wait();
                out.record(1, &[count(store).into()])
            }),
        )
        .unwrap();
    gate.wait();
    writer.execute_batch("DELETE FROM item WHERE n = 1; INSERT INTO item VALUES (4), (5), (6);").unwrap();
    gate.wait();
    let bytes = bytes_of(&completed(&reads, id));
    writer.execute_batch("DELETE FROM item;").unwrap();
    // The transaction closed with the read: the log can be reset.
    let busy: i64 = writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)).unwrap();
    assert_eq!(busy, 0);
    assert_eq!(delivered(&reads, id, bytes), b"[1,3]\n[1,3]\n");
    reads.release(id).unwrap();
    reads.join();
}

/// Four paged results are held while four other reads are accepted and
/// served; a fifth paged read is refused although places are left.
#[test]
fn paged_results_leave_half_the_capacity_and_both_threads_to_other_reads() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let held: Vec<u64> = (0..PAGED_READS)
        .map(|_| reads.submit_paged("read_failed", records(5_000, None)).unwrap())
        .collect();
    let sizes: Vec<u64> = held.iter().map(|id| bytes_of(&completed(&reads, *id))).collect();
    assert_eq!(reads.submit_paged("read_failed", records(1, None)), Err(Refused::Capacity));
    // Their threads are free again: a Backup read and ordinary reads run.
    let backup = reads.submit_backup("read_failed", Box::new(|_| Ok(json!("backup")))).unwrap();
    let mut others = vec![backup];
    while held.len() + others.len() < READS {
        others.push(reads.submit("read_failed", generation()).unwrap());
    }
    assert_eq!(fx.in_use(), Need::new(READS, READS_BYTES - SNAPSHOT_TABLE_BYTES - BACKUP_CACHE_BYTES));
    assert_eq!(reads.submit("read_failed", generation()), Err(Refused::Capacity));
    for id in &others {
        assert!(matches!(completed(&reads, *id), View::Completed(_)));
    }
    for (id, bytes) in held.iter().zip(sizes) {
        assert_eq!(delivered(&reads, *id, bytes).len() as u64, bytes);
        reads.release(*id).unwrap();
    }
    // Released paged places serve paged reads again.
    let again = reads.submit_paged("read_failed", records(1, None)).unwrap();
    bytes_of(&completed(&reads, again));
    reads.join();
}

/// A blocked paged read leaves the other thread to ordinary reads.
#[test]
fn a_slow_paged_read_holds_up_no_other_read() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let gate = Arc::new(Barrier::new(2));
    let slow = reads.submit_paged("read_failed", records(1, Some(Arc::clone(&gate)))).unwrap();
    gate.wait();
    for _ in 0..3 {
        let quick = reads.submit("read_failed", generation()).unwrap();
        assert!(matches!(completed(&reads, quick), View::Completed(_)));
        reads.release(quick).unwrap();
    }
    assert_eq!(reads.query(slow).unwrap(), View::Pending);
    gate.wait();
    bytes_of(&completed(&reads, slow));
    reads.join();
}

/// A result beyond the ceiling returns its storage and reservation at once
/// and keeps only its failure, still known to its owner, whose descriptor
/// is therefore not reclaimed as that of an expired read.
#[test]
fn a_result_beyond_the_ceiling_keeps_only_its_failure() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let failed: Vec<u64> = (0..READS)
        .map(|_| {
            let id = reads.submit_paged("read_failed", oversized()).unwrap();
            let View::Failed(code, message) = completed(&reads, id) else { panic!("not refused") };
            assert_eq!(code, SNAPSHOT_TOO_LARGE);
            assert!(message.contains(&CEILING_BYTES.to_string()) && message.len() < MAX_ERROR_BYTES);
            assert_eq!(fx.in_use(), Need::default(), "nothing of it is held");
            assert_eq!(reads.page_with(id, 0, |_| ()), Err(PageRefused::Invalid));
            id
        })
        .collect();
    // The failures take the service's places, which stay bounded, until
    // they are released.
    assert_eq!(reads.submit("read_failed", generation()), Err(Refused::Capacity));
    for id in &failed {
        assert!(reads.query_with(*id, |_| ()).is_ok(), "known to owner reclamation");
        reads.release(*id).unwrap();
    }
    let id = reads.submit_paged("read_failed", records(1, None)).unwrap();
    bytes_of(&completed(&reads, id));
    reads.join();
}

static REFUSED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Whether the storage of a paged read of `database` is to fail.
pub(in crate::reads) fn refuse_allocation(database: &Path) -> bool {
    REFUSED.lock().unwrap().iter().any(|refused| refused == database)
}

#[test]
fn storage_that_cannot_be_allocated_fails_the_read_alone() {
    let fx = Fixture::new();
    let reads = fx.reads();
    REFUSED.lock().unwrap().push(fx.db.clone());
    let id = reads.submit_paged("read_failed", records(1, None)).unwrap();
    let View::Failed(code, _) = completed(&reads, id) else { panic!("not refused") };
    assert_eq!(code, SNAPSHOT_ALLOCATION_FAILED);
    assert_eq!(fx.in_use(), Need::default());
    // Other reads need no such storage.
    let small = reads.submit("read_failed", generation()).unwrap();
    assert!(matches!(completed(&reads, small), View::Completed(_)));
    REFUSED.lock().unwrap().retain(|refused| *refused != fx.db);
    let id = reads.submit_paged("read_failed", records(1, None)).unwrap();
    bytes_of(&completed(&reads, id));
    reads.join();
}

/// Taking pages never extends the retention: a result expires that long
/// after its completion, with its storage and reservation.
#[test]
fn a_result_expires_from_its_completion_whatever_is_taken() {
    let fx = Fixture::new();
    let retention = Duration::from_millis(600);
    let reads = Reads::with_test_retention(&fx.db, GENERATION, Arc::clone(&fx.ledger), retention);
    let id = reads.submit_paged("read_failed", records(60_000, None)).unwrap();
    bytes_of(&completed(&reads, id));
    let begun = Instant::now();
    let mut offset = 0;
    let ended = loop {
        match reads.page_with(id, offset, |page| page.next) {
            Ok(next) => offset = next,
            Err(refused) => break refused,
        }
        assert!(begun.elapsed() < retention * 2, "retained while its pages were taken");
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(ended, PageRefused::Unknown(Unknown { expired: true }));
    assert_eq!(fx.in_use(), Need::default());
    reads.join();
}

/// A read released while it is served leaves nothing once it is done.
#[test]
fn a_paged_read_released_while_served_leaves_nothing() {
    let fx = Fixture::new();
    let reads = fx.reads();
    let gate = Arc::new(Barrier::new(2));
    let id = reads.submit_paged("read_failed", records(1, Some(Arc::clone(&gate)))).unwrap();
    gate.wait();
    reads.release(id).unwrap();
    assert_eq!(fx.in_use(), PAGED, "its storage is still in use");
    assert_eq!(reads.page_with(id, 0, |_| ()), Err(PageRefused::Unknown(Unknown { expired: true })));
    gate.wait();
    assert!(reads.wait_idle(WAIT));
    assert_eq!(fx.in_use(), Need::default());
    reads.join();
}

/// Retirement and a Restore's suspension discard a retained result and end
/// one being written between two records; a resumed service answers for its
/// new generation only.
#[test]
fn retirement_and_suspension_discard_every_result() {
    for restoring in [false, true] {
        let fx = Fixture::new();
        let reads = fx.reads();
        let kept = reads.submit_paged("read_failed", records(5_000, None)).unwrap();
        bytes_of(&completed(&reads, kept));
        reads.page_with(kept, 0, |_| ()).unwrap();
        let gate = Arc::new(Barrier::new(2));
        let writing = reads.submit_paged("read_failed", records(1_000_000, Some(Arc::clone(&gate)))).unwrap();
        gate.wait();
        if restoring { reads.suspend() } else { reads.retire() }
        assert!(matches!(reads.query(kept).unwrap(), View::Failed("read_unavailable", _)));
        assert_eq!(fx.in_use(), PAGED, "only the read still being served holds storage");
        gate.wait();
        let deadline = Instant::now() + WAIT;
        if restoring {
            assert_eq!(reads.suspension_settled_by(deadline), Some(true));
        } else {
            assert!(reads.join_by(deadline) && reads.closed_cleanly());
        }
        assert!(matches!(reads.query(writing).unwrap(), View::Failed("read_unavailable", _)));
        assert_eq!(fx.in_use(), Need::default());
        for id in [kept, writing] {
            assert_eq!(reads.page_with(id, 0, |_| ()), Err(PageRefused::Invalid));
        }
        if !restoring {
            assert_eq!(reads.submit_paged("read_failed", records(1, None)), Err(Refused::Retired));
            continue;
        }
        assert_eq!(reads.submit_paged("read_failed", records(1, None)), Err(Refused::Replacing));
        // Resumed for another generation, nothing is read from this one.
        reads.resume("fedcba9876543210fedcba9876543210").unwrap();
        reads.admit();
        let stale = reads.submit_paged("read_failed", records(1, None)).unwrap();
        assert!(matches!(completed(&reads, stale), View::Failed("read_failed", _)));
        assert_eq!(fx.in_use(), Need::default());
        reads.join();
    }
}

/// The approved fixed accounting of the retained results (Linux AMD64).
#[test]
fn the_retained_results_take_exactly_their_approved_accounting() {
    #[allow(dead_code)]
    struct WithoutTable {
        next: u64,
        queue: VecDeque<u64>,
        entries: HashMap<u64, Entry>,
        serving: usize,
        serving_backups: usize,
        retired: bool,
        suspended: bool,
        excluding: bool,
        generation: String,
        live: usize,
        close_failed: bool,
    }
    let slot = (size_of::<Instant>(), size_of::<Vec<u8>>(), size_of::<SnapshotSlot>(), size_of::<Option<SnapshotSlot>>());
    let table = (size_of::<[Option<SnapshotSlot>; PAGED_READS]>(), size_of::<Reservation>(), size_of::<SnapshotTable>());
    let growth = size_of::<Inner>() - size_of::<WithoutTable>();
    println!(
        "C-4 layout: Instant {} Vec {} slot {} Option<slot> {}; slots {} reservation {} table {}; Inner {} (+{growth}) Entry {} Reads {}",
        slot.0, slot.1, slot.2, slot.3, table.0, table.1, table.2, size_of::<Inner>(), size_of::<Entry>(), size_of::<Reads>(),
    );
    assert_eq!(slot, (16, 24, 56, 56));
    assert_eq!(table, (224, 208, 432));
    assert_eq!(growth, 432);
    assert_eq!(PAGED_READ_BYTES, 33_554_432 + 65_536 + 32);
    assert_eq!(READS_BYTES, 4 * 33_620_000 + 4 * 65_408 + 432 + 174_376);
    let fx = Fixture::new();
    let reads = fx.reads();
    assert_eq!(fx.ledger.in_use(Resource::Reads), Need::new(0, 432), "the table's own reservation");
    reads.join();
    drop(reads);
    assert_eq!(fx.ledger.in_use(Resource::Reads), Need::default());
}
