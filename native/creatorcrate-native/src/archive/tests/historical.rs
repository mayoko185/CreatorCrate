//! Recovery of historical operations whose records exceed what the protected
//! share of `Resource::Outcomes` holds (D2-HIST03): the recovery job, its
//! entries, the shared registration and cleanup and the write owner are the
//! production ones, over real SQLite records and real retained files. Only
//! the records' origin is constructed: they are what an execution of
//! replacements leaves at the phase given, written in bulk.
//!
//! Every outcome unit but one is held elsewhere throughout, so a settlement
//! that had two outcomes outstanding at once, or gave its unit up between
//! two steps, could not go on.

use super::*;
use crate::durable::{OPERATION_MARKER, RECORDED_ITEM_BYTES, marker_text, private_dir};
use crate::jobs::resources::Capacity;
use crate::jobs::{Class, Need, Reservation, Resource};
use crate::persistence::records::{ItemRecord, ItemState};
use crate::recovery::Condition;
use crate::recovery::generated::Entries;
use rusqlite::{Connection, params};

const PERMIT: &str = "abababababababababababababababab";
/// The protected share of the reduced engines, in outcomes.
const SHARE: usize = 4;
/// The catalogue rows a registration of the recorded replacements updated:
/// an incumbent's has the size 0 ([`History::record`]).
const REGISTERED: &str = "SELECT count(*) FROM generated_artifacts WHERE size_bytes = 10";

/// An operation of replacements, each a capture and the replacement at its
/// path, in the order an execution takes them.
struct History {
    n: u8,
    /// Applied, their originals disposed of by an earlier cleanup.
    disposed: u32,
    /// Applied, their originals retained.
    retained: u32,
    /// One more pair was admitted, its call possibly issued.
    in_flight: bool,
    /// Planned and never admitted.
    unadmitted: u32,
    phase: &'static str,
    /// The permit of the round's receipt, where one is recorded.
    receipt: Option<&'static str>,
}

impl History {
    fn new(n: u8, retained: u32, phase: &'static str) -> History {
        History {
            n,
            disposed: 0,
            retained,
            in_flight: false,
            unadmitted: 0,
            phase,
            receipt: None,
        }
    }

    fn applied(&self) -> u32 {
        self.disposed + self.retained
    }

    fn path(&self, pair: u32) -> String {
        format!("out/{}-{pair:06}.zip", self.n)
    }

    /// Records it, the catalogue rows of the originals it retains and the
    /// private directory it left, with each of them in its slot.
    fn record(&self, fx: &Staging7) -> OperationId {
        let operation = archive_operation(self.n);
        let id = operation.id.clone();
        let mut store = fx.store();
        store.write(|w| w.insert_operation(&operation)).unwrap();
        store.close().unwrap();
        let facts = json!({
            "plan": { "relativePath": "@path@" },
            "authorization": { "archive": { "kind": "zip", "artifact": {
                "id": "@id@", "sha256": "b".repeat(64), "output_provenance": null,
            } } },
            "sha256": "a".repeat(64),
            "size_bytes": 10,
            "modified": { "seconds": 1_700_000_000, "nanoseconds": 0 },
            "provenance": null,
        });
        let admitted = self.applied() + u32::from(self.in_flight);
        let round = u32::from(self.phase != "executing");
        let mut conn = database(fx);
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO native_operation_items
                 (operation_id, ordinal, effect, path, state, retained_slot, retained_kind, pending,
                  registered_round, detail, registration_context)
             WITH RECURSIVE pair(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM pair WHERE i + 1 < ?2),
                  half(h) AS (VALUES (0), (1)),
                  item(i, h, path) AS (SELECT i, h, printf('out/%d-%06d.zip', ?3, i) FROM pair, half)
             SELECT ?1, 2 * i + h, iif(h = 0, 'capture', 'replace'), path,
                    iif(i < ?5, 'applied', 'planned'),
                    iif(h = 0 AND i >= ?4 AND i < ?5, printf('work-%d', i), NULL),
                    iif(h = 0 AND i >= ?4 AND i < ?5, 'file', NULL),
                    i >= ?4 AND i < ?6,
                    iif(?7 > 0 AND i < ?5, ?7, NULL),
                    iif(h = 0 AND i < ?4, 'disposed of', NULL),
                    iif(h = 0, ?8, replace(replace(?9, '@path@', path), ?10, ?3 * 1000000 + i + 1))
             FROM item ORDER BY i, h",
            params![
                id.as_str(),
                admitted + self.unadmitted,
                self.n,
                self.disposed,
                self.applied(),
                admitted,
                round,
                SUPERSEDED,
                facts.to_string(),
                "\"@id@\""
            ],
        )
        .unwrap();
        tx.execute(
            "UPDATE native_operations SET phase = ?2, registration_round = ?3, permit_token = iif(?3 > 0, ?4, NULL)
             WHERE operation_id = ?1",
            params![id.as_str(), self.phase, round, PERMIT],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO generated_artifacts
                 (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
             SELECT ?2 * 1000000 + ordinal / 2 + 1, 7, path, 'zip', 'archives', 'standalone', ?3, 0
             FROM native_operation_items WHERE operation_id = ?1 AND retained_slot IS NOT NULL",
            params![id.as_str(), self.n, "b".repeat(64)],
        )
        .unwrap();
        if let Some(permit) = self.receipt {
            tx.execute(
                "INSERT INTO native_registration_receipts
                     (operation_id, registration_round, permit_token, reply, committed_at) VALUES (?1, 1, ?2, '{}', 1)",
                params![id.as_str(), permit],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let private = private(fx, &id);
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join(OPERATION_MARKER), marker_text(GENERATION, &id)).unwrap();
        for pair in self.disposed..self.applied() {
            let slot = private.join(format!("work-{pair}"));
            std::fs::create_dir(&slot).unwrap();
            let path = self.path(pair);
            std::fs::write(slot.join(path.rsplit('/').next().unwrap()), format!("original {pair}")).unwrap();
        }
        id
    }
}

fn database(fx: &Staging7) -> Connection {
    let conn = Connection::open(fx.scratch.path.join("app.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    conn
}

fn private(fx: &Staging7, id: &OperationId) -> PathBuf {
    fx.scratch.path.join("native").join(private_dir(id))
}

/// How many originals the operation's private directory still holds.
fn originals(fx: &Staging7, id: &OperationId) -> usize {
    let Ok(slots) = std::fs::read_dir(private(fx, id)) else {
        return 0;
    };
    slots
        .map(|slot| slot.unwrap().path())
        .filter(|slot| slot.is_dir())
        .map(|slot| std::fs::read_dir(slot).unwrap().count())
        .sum()
}

fn count(fx: &Staging7, sql: &str) -> usize {
    let found: i64 = database(fx).query_row(sql, [], |row| row.get(0)).unwrap();
    usize::try_from(found).unwrap()
}

/// What `items` items' outcomes take.
fn outcomes(items: usize) -> Need {
    Need::new(items, items as u64 * RECORDED_ITEM_BYTES)
}

/// An engine whose outcomes are [`SHARE`] ordinary and [`SHARE`] protected.
fn reduced_engine() -> Arc<Engine> {
    let limits = EngineLimits {
        specification_bytes: 1 << 20,
        affected_paths: 100,
        ..EngineLimits::QUALIFICATION
    };
    let share = Capacity {
        total: outcomes(2 * SHARE),
        protected: outcomes(SHARE),
    };
    let capacities = crate::jobs::capacities(&limits).with(Resource::Outcomes, share);
    Arc::new(Engine::with_capacities(limits, Arc::new(Instant::now), capacities).unwrap())
}

/// Holds every ordinary outcome of `engine` but `ordinary` of them, and
/// every protected one but `protected`.
fn hold_all_but(engine: &Engine, ordinary: usize, protected: usize) -> Vec<Reservation> {
    let mut held = Vec::new();
    for (class, left) in [(Class::Ordinary, ordinary), (Class::Entry, protected)] {
        let before = held.len();
        while let Ok(unit) = engine.resources().reserve(class, &[(Resource::Outcomes, outcomes(1))]) {
            held.push(unit);
        }
        assert!(held.len() - before >= left, "{class:?}");
        held.truncate(held.len() - left);
    }
    held
}

/// The check's outcome: its entries and `operation`'s phase and conditions.
fn checked<'c>(check: &'c Snapshot, operation: &OperationId) -> (Entries, Phase, &'c [Condition]) {
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    let Some(crate::recovery::job::Outcome::Checked { reports, entries, unfinished, .. }) =
        check.result.as_ref().unwrap().0.downcast_ref()
    else {
        panic!("a check outcome: {check:?}")
    };
    assert_eq!(*unfinished, None);
    let report = reports.iter().find(|report| &report.operation_id == operation).expect("a report of the operation");
    (*entries, report.phase, &report.conditions)
}

/// The recovery gave back everything but `held`, and owns nothing.
fn given_back(engine: &Engine, held: Vec<Reservation>) {
    assert_eq!(engine.resources().in_use(Resource::Outcomes), outcomes(held.len()));
    drop(held);
    for resource in [Resource::Continuations, Resource::DatabaseRequests, Resource::Outcomes, Resource::Structures] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert!(engine.owned_operations(GENERATION).is_empty());
}

/// Whether reserving an outcome for each of `retained` captures, as a
/// recovered entry once did, could ever succeed on `engine`.
fn reservable_per_capture(engine: &Engine, retained: usize) -> bool {
    !matches!(
        engine.resources().reserve(Class::Entry, &[(Resource::Outcomes, outcomes(retained))]),
        Err(exhausted) if exhausted.never
    )
}

fn items(fx: &Staging7, id: &OperationId) -> Vec<ItemRecord> {
    fx.store().items(id).unwrap()
}

/// D2-HIST03: an operation left `registering` with fewer retained captures
/// than the protected share has outcomes, as many, one more, and several
/// times as many. With every ordinary outcome taken and one protected one
/// free, each is entered, its round registered once and every original
/// disposed of, one recorded after another, and it settles; each file and
/// the directory is removed under one permit each.
#[test]
fn retained_captures_below_at_and_above_the_protected_share_settle_with_one_outcome() {
    for retained in [SHARE - 1, SHARE, SHARE + 1, 5 * SHARE] {
        let fx = Staging7::new();
        let id = History::new(1, u32::try_from(retained).unwrap(), "registering").record(&fx);
        assert_eq!(fx.store().extent(&id).unwrap().unwrap().retained, retained);
        assert_eq!(originals(&fx, &id), retained);
        let engine = reduced_engine();
        assert_eq!(reservable_per_capture(&engine, retained), retained <= SHARE);
        let held = hold_all_but(&engine, 0, 1);
        let check = recovery_check(&fx, &engine, 1);
        let (entries, phase, conditions) = checked(&check, &id);
        assert_eq!((phase, conditions.len()), (Phase::Settled, 0), "{retained} retained");
        assert_eq!((entries.entered, entries.settled, entries.deferred, entries.lost), (1, 1, 0, 0));
        assert_eq!((entries.issued, entries.replayed), (retained + 1, 0), "each original, then the directory");
        assert_eq!(count(&fx, REGISTERED), retained);
        assert_eq!(count(&fx, "SELECT count(*) FROM native_registration_receipts"), 1);
        assert!(items(&fx, &id).iter().all(|item| !item.pending && item.retained_slot.is_none()));
        assert_eq!(originals(&fx, &id), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        given_back(&engine, held);
    }
}

/// D2-HIST03 (interrupted executions): more items than a live operation of
/// this engine could reserve for, recorded as applied, admitted, or planned
/// and never admitted. The admitted call becomes uncertain and stays
/// protected, never repeated; what was never admitted is not applied and
/// protects nothing; what was applied is registered, and only its originals
/// are disposed of. A second check changes nothing.
#[test]
fn an_interrupted_execution_above_the_share_keeps_only_its_admitted_call_uncertain() {
    let fx = Staging7::new();
    let (applied, unadmitted) = (SHARE + 2, 3 * SHARE);
    let history = History {
        in_flight: true,
        unadmitted: u32::try_from(unadmitted).unwrap(),
        ..History::new(1, u32::try_from(applied).unwrap(), "executing")
    };
    let id = history.record(&fx);
    let engine = reduced_engine();
    let recorded = 2 * (applied + 1 + unadmitted);
    assert_eq!(fx.store().extent(&id).unwrap().unwrap().items, recorded);
    assert!(!reservable_per_capture(&engine, recorded));
    let held = hold_all_but(&engine, 0, 1);
    let check = recovery_check(&fx, &engine, 1);
    let (entries, phase, conditions) = checked(&check, &id);
    assert_eq!((phase, entries.entered, entries.issued), (Phase::Attention, 1, applied), "{conditions:?}");
    let uncertain = 2 * applied;
    for ordinal in [uncertain, uncertain + 1] {
        let ordinal = u32::try_from(ordinal).unwrap();
        assert!(
            conditions.iter().any(|c| matches!(c, Condition::Uncertain { ordinal: at, .. } if *at == ordinal)),
            "{conditions:?}"
        );
    }
    let after = items(&fx, &id);
    let states = |state: ItemState, pending: bool| {
        after.iter().filter(|item| item.state == state && item.pending == pending).map(|item| item.ordinal as usize).collect::<Vec<_>>()
    };
    assert_eq!(states(ItemState::Applied, false), (0..uncertain).collect::<Vec<_>>());
    assert_eq!(states(ItemState::Uncertain, true), [uncertain, uncertain + 1]);
    assert_eq!(states(ItemState::NotApplied, false), (uncertain + 2..recorded).collect::<Vec<_>>());
    assert_eq!(after.iter().filter(|item| item.registered_round == Some(1)).count(), uncertain);
    assert_eq!(count(&fx, REGISTERED), applied);
    assert_eq!(originals(&fx, &id), 0);
    let pending: Vec<String> = fx.store().pending(Some(7), "projects").unwrap().into_iter().map(|p| p.path).collect();
    let path = history.path(u32::try_from(applied).unwrap());
    assert_eq!(pending, [path.clone(), path]);

    let check = recovery_check(&fx, &engine, 2);
    let (entries, phase, _) = checked(&check, &id);
    assert_eq!((phase, entries.issued), (Phase::Attention, 0));
    assert_eq!(items(&fx, &id), after);
    given_back(&engine, held);
}

/// D2-HIST03 (known outcomes, interruption while recording): an issued
/// disposal whose recording the database refuses for good ends its
/// operation's recovery with that outcome reported, never discarded:
/// nothing further is issued, its original is known to be gone, and every
/// other one is untouched and protected. The next session's check never
/// issues that disposal again (its record was withdrawn before its permit),
/// and settles the rest.
#[test]
fn an_outcome_that_cannot_be_recorded_is_reported_and_never_issued_again() {
    let fx = Staging7::new();
    let retained = SHARE + 2;
    let history = History {
        receipt: Some(PERMIT),
        ..History::new(1, u32::try_from(retained).unwrap(), "attention")
    };
    let id = history.record(&fx);
    let engine = reduced_engine();
    let writer = Store::open_expecting(&fx.scratch.path.join("app.db"), GENERATION).unwrap();
    writer.run_on_connection(
        "CREATE TEMP TRIGGER refuse_outcome BEFORE UPDATE ON main.native_operation_items
         WHEN NEW.ordinal = 4 AND NEW.detail = 'disposed of'
         BEGIN SELECT RAISE(ABORT, 'outcome refused'); END;",
    );
    engine.start_writer_with(writer).unwrap();
    let held = hold_all_but(&engine, 0, 1);
    let check = recovery_check(&fx, &engine, 1);
    let (entries, phase, conditions) = checked(&check, &id);
    assert_eq!((phase, entries.issued), (Phase::Attention, 3), "two recorded, the third not");
    assert!(
        conditions.iter().any(|condition| matches!(
            condition,
            Condition::DatabaseFailure { detail, .. } if detail.starts_with("an issued action's outcome is not recorded")
        )),
        "{conditions:?}"
    );
    assert_eq!(originals(&fx, &id), retained - 3);
    let left = items(&fx, &id);
    assert!(left[4].retained_slot.is_some() && left[4].retained_kind.is_none(), "{:?}", left[4]);
    assert_eq!(left[4].detail.as_deref(), Some("disposal issued"), "admitted, its outcome not recorded");
    assert!(left[6..].iter().all(|item| item.pending));
    given_back(&engine, held);
    assert!(engine.join().settled());

    let engine = reduced_engine();
    let held = hold_all_but(&engine, 0, 1);
    let check = recovery_check(&fx, &engine, 1);
    let (entries, phase, conditions) = checked(&check, &id);
    assert_eq!((phase, conditions.len()), (Phase::Settled, 0));
    assert_eq!(entries.issued, (retained - 3) + 2, "the other originals, the emptied slot and the directory");
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    given_back(&engine, held);
}

/// D2-HIST03 (registration evidence), each with more retained captures than
/// the share holds. A receipt already committed settles the round without
/// registering it twice. A round with neither receipt nor refusal is
/// requested again under its own permit and registered. A receipt under
/// another permit contradicts the records, and nothing is changed or
/// removed.
#[test]
fn receipts_missing_proof_and_contradictions_above_the_share_keep_their_authority() {
    let retained = SHARE + 1;
    for (phase, receipt, artifacts) in
        [("registering", Some(PERMIT), Some(0)), ("attention", None, Some(retained)), ("registering", Some("cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"), None)]
    {
        let fx = Staging7::new();
        let history = History {
            receipt,
            ..History::new(1, u32::try_from(retained).unwrap(), phase)
        };
        let id = history.record(&fx);
        let before = items(&fx, &id);
        let engine = reduced_engine();
        let held = hold_all_but(&engine, 0, 1);
        let check = recovery_check(&fx, &engine, 1);
        let (entries, after, conditions) = checked(&check, &id);
        let registered = count(&fx, REGISTERED);
        let receipts = count(&fx, "SELECT count(*) FROM native_registration_receipts");
        assert_eq!(receipts, 1);
        if let Some(artifacts) = artifacts {
            assert_eq!((after, conditions.len()), (Phase::Settled, 0), "{phase} {receipt:?}");
            assert_eq!((registered, entries.issued), (artifacts, retained + 1));
            assert!(fx.native().is_empty(), "{:?}", fx.native());
            let permit: String = database(&fx)
                .query_row("SELECT permit_token FROM native_registration_receipts", [], |row| row.get(0))
                .unwrap();
            assert_eq!(permit, PERMIT);
        } else {
            assert_eq!((after, registered, entries.issued), (Phase::Registering, 0, 0), "{conditions:?}");
            assert_eq!(items(&fx, &id), before);
            assert_eq!(originals(&fx, &id), retained);
        }
        given_back(&engine, held);
    }
}

/// D2-HIST03 (Retry): a round the catalogue refuses keeps every original,
/// more of them than either share holds, and is not registered again by
/// itself. "Retry registration" needs one ordinary outcome, not one of each
/// original: it registers the round and settles the operation.
#[test]
fn a_refused_round_above_the_share_is_retried_with_one_ordinary_outcome() {
    let fx = Staging7::new();
    let retained = SHARE + 1;
    let id = History::new(1, u32::try_from(retained).unwrap(), "registering").record(&fx);
    // The last replacement's incumbent is no longer the one it was
    // authorized to replace.
    let recorded = |digest: &str| {
        database(&fx)
            .execute(
                "UPDATE generated_artifacts SET sha256 = ?1 WHERE id = (SELECT max(id) FROM generated_artifacts)",
                [digest.repeat(64)],
            )
            .unwrap();
    };
    recorded("c");
    let engine = reduced_engine();
    let held = hold_all_but(&engine, 1, 1);
    for submission in [1, 2] {
        let check = recovery_check(&fx, &engine, submission);
        let (entries, phase, conditions) = checked(&check, &id);
        assert_eq!((phase, entries.issued), (Phase::Attention, 0));
        assert!(conditions.contains(&Condition::RegistrationRefused { round: 1 }), "{conditions:?}");
        assert_eq!(originals(&fx, &id), retained);
        assert_eq!(count(&fx, REGISTERED), 0);
    }
    recorded("b");
    let retry = json!({ "action": "retry_registration", "operation_id": id.as_str() });
    let check = recovery_job(&fx, &engine, 3, retry);
    let (entries, phase, conditions) = checked(&check, &id);
    assert_eq!((phase, conditions.len()), (Phase::Settled, 0));
    assert_eq!((entries.settled, entries.issued), (1, retained + 1));
    assert_eq!(count(&fx, REGISTERED), retained);
    assert_eq!(count(&fx, "SELECT count(*) FROM native_registration_receipts"), 1);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    given_back(&engine, held);
}

/// D2-HIST03 (further rounds): a committed round retaining more originals
/// than the share holds, and one more applied pair no round registered. The
/// cleanup hands its one unit to round 2's registration and has it back:
/// both rounds hold a receipt, the unregistered pair alone is registered,
/// and the originals of both are disposed of, each once.
#[test]
fn a_further_round_above_the_share_carries_the_one_outcome_there_and_back() {
    let fx = Staging7::new();
    let retained = SHARE + 2;
    let history = History {
        receipt: Some(PERMIT),
        ..History::new(1, u32::try_from(retained).unwrap(), "attention")
    };
    let id = history.record(&fx);
    let last = i64::try_from(2 * (retained - 1)).unwrap();
    database(&fx)
        .execute("UPDATE native_operation_items SET registered_round = NULL WHERE ordinal >= ?1", [last])
        .unwrap();
    let engine = reduced_engine();
    let held = hold_all_but(&engine, 0, 1);
    let check = recovery_check(&fx, &engine, 1);
    let (entries, phase, conditions) = checked(&check, &id);
    assert_eq!((phase, conditions.len()), (Phase::Settled, 0));
    assert_eq!(entries.issued, retained + 1);
    let rounds: Vec<u32> = database(&fx)
        .prepare("SELECT registration_round FROM native_registration_receipts ORDER BY 1")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rounds, [1, 2]);
    assert_eq!(count(&fx, REGISTERED), 1);
    assert_eq!(items(&fx, &id).iter().filter(|item| item.registered_round == Some(2)).count(), 2);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    given_back(&engine, held);
}

/// D2-HIST01, D2-HIST03, under the production limits and capacities: one
/// operation that retained 120 500 originals (241 000 items), whose cleanup
/// was interrupted with 24 left, and one interrupted while executing with
/// 120 602 items, of which 24 originals are retained, one call was admitted
/// and the rest never were. Neither could reserve an outcome for each
/// capture or item: 120 000 is all the protected share holds. One check
/// enters both beside a full ordinary share; the first settles, and the
/// second keeps only its admitted call uncertain and protected.
#[test]
#[ignore = "records and recovers 361 602 items; run by itself on disposable storage"]
fn operations_of_more_than_120_000_items_are_recovered_under_the_production_limits() {
    const LEFT: u32 = 24;
    let started = Instant::now();
    let fx = Staging7::new();
    let interrupted_cleanup = History {
        disposed: 120_500 - LEFT,
        receipt: Some(PERMIT),
        ..History::new(1, LEFT, "attention")
    };
    let interrupted_execution = History {
        in_flight: true,
        unadmitted: 60_276,
        ..History::new(2, LEFT, "executing")
    };
    let (cleaned, classified) = (interrupted_cleanup.record(&fx), interrupted_execution.record(&fx));
    let engine = Arc::new(Engine::new(EngineLimits::production()).unwrap());
    let share = engine.resources().capacities().get(Resource::Outcomes);
    assert_eq!(share.protected, outcomes(120_000), "the approved production share");
    let extent = |id: &OperationId| fx.store().extent(id).unwrap().unwrap();
    assert_eq!((extent(&cleaned).items, extent(&cleaned).retained), (241_000, 120_500));
    assert_eq!(extent(&classified).items, 120_602);
    assert!(!reservable_per_capture(&engine, 120_500) && !reservable_per_capture(&engine, 120_602));
    let recorded = started.elapsed();
    let ordinary = Need::new(share.total.count - share.protected.count, share.total.bytes - share.protected.bytes);
    let held = engine.resources().reserve(Class::Ordinary, &[(Resource::Outcomes, ordinary)]).unwrap();

    let check = submit_recovery(&fx, &engine, 1, json!({ "action": "check" }));
    let mut peak = 0;
    while engine.status(check).unwrap().state == JobState::Running || engine.status(check).unwrap().state == JobState::Queued {
        assert!(started.elapsed() < Duration::from_secs(300), "the check never settled");
        peak = peak.max(engine.resources().in_use(Resource::Outcomes).count - ordinary.count);
        thread::sleep(Duration::from_millis(1));
    }
    let check = engine.status(check).unwrap();
    println!(
        "recorded in {recorded:?}, checked in {:?}; peak protected outcomes {peak}",
        started.elapsed() - recorded
    );
    assert!((1..=2).contains(&peak), "one outcome for each operation: {peak}");

    let (entries, phase, conditions) = checked(&check, &cleaned);
    assert_eq!((phase, conditions.len()), (Phase::Settled, 0));
    assert_eq!((entries.entered, entries.settled, entries.deferred, entries.lost), (2, 1, 0, 0));
    assert_eq!(entries.issued, 2 * LEFT as usize + 1, "every original left, and the settled one's directory");
    let (_, phase, conditions) = checked(&check, &classified);
    assert_eq!(phase, Phase::Attention);
    assert!(conditions.iter().any(|c| matches!(c, Condition::Uncertain { ordinal: 48, .. })), "{conditions:?}");
    let classified_as = |state: &str, pending: u8| {
        count(
            &fx,
            &format!(
                "SELECT count(*) FROM native_operation_items
                 WHERE operation_id = '{}' AND state = '{state}' AND pending = {pending}",
                classified.as_str()
            ),
        )
    };
    assert_eq!(classified_as("applied", 0), 48);
    assert_eq!(classified_as("uncertain", 1), 2);
    assert_eq!(classified_as("not_applied", 0), 120_552);
    assert_eq!(count(&fx, REGISTERED), LEFT as usize, "round 1 of the second alone");
    assert_eq!((originals(&fx, &cleaned), originals(&fx, &classified)), (0, 0));
    assert!(!private(&fx, &cleaned).exists() && private(&fx, &classified).exists());
    drop(held);
    given_back(&engine, Vec::new());
}
