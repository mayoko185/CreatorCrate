//! Category deletions through the compositions that act on them: recovery
//! jobs parsed and composed as a session composes them (`Work::Recovery`:
//! "Check again" entering the settlement as a child, the handover of a retry
//! or a disposal, the synchronous body), live deletions at their capture,
//! eligibility and registration boundaries, a reader holding what a capture
//! vacates, and the records-only Recovery Details.

use super::*;
use crate::archive::tests::resumable::registration::{Read, Reading};
use crate::persistence::category::Identified;
use crate::persistence::generated::{ARCHIVE_LABEL, Reattempt, Registered, Standing};
use crate::persistence::records::{ItemOutcome, NewItem, NewOperation};
use crate::recovery::job as recovery_job;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

static RECOVERIES: AtomicU64 = AtomicU64::new(5000);

/// The permit the fixture's hand-written rounds are issued under.
const PERMIT: &str = "feedfacefeedfacefeedfacefeedface";

/// The fixture's storage composed as the worker composes it for recovery:
/// with the business dispositions of generated operations and category
/// deletions (`main.rs`), which the fixture's own composition leaves out.
fn production(fx: &Fixture) -> Arc<Composition> {
    let composition = Composition::open(
        &fx.database(),
        GENERATION,
        &fx.scratch.path.join("projects"),
        &fx.scratch.path.join("native"),
        "projects",
    )
    .unwrap();
    Arc::new(composition.with_dispositions(|record, item| {
        crate::generated::disposition(record, item).or_else(|| disposition(record, item))
    }))
}

/// Runs a recovery job of project 7 with `action`'s fields to its end, parsed
/// and composed as the session does, and returns it with its summary.
fn recover(composition: &Arc<Composition>, engine: &Engine, action: Value) -> (Snapshot, Value) {
    let mut job = json!({
        "kind": "recovery",
        "project": "7",
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
    });
    for (key, value) in action.as_object().unwrap() {
        job[key] = value.clone();
    }
    let request = recovery_job::parse(job.as_object().unwrap(), "7", engine).unwrap();
    let work = recovery_job::work(composition, request);
    let id = engine.submit(RECOVERIES.fetch_add(1, Ordering::SeqCst), "7", work).unwrap().id;
    let done = terminal(engine, id);
    let summary = done.result.as_ref().and_then(recovery_job::summary).unwrap_or(Value::Null);
    (done, summary)
}

fn check(composition: &Arc<Composition>, engine: &Engine) -> Value {
    let (done, summary) = recover(composition, engine, json!({ "action": "check" }));
    assert_eq!(done.state, JobState::Succeeded, "{done:?} {summary}");
    summary
}

/// Whether a recovery job's summary is a refusal naming `text`.
fn refused(summary: &Value, text: &str) -> bool {
    summary["status"] == "refused" && summary["reason"].as_str().is_some_and(|reason| reason.contains(text))
}

/// The operation's record and items as the records hold them.
fn rows(fx: &Fixture, id: &OperationId) -> String {
    let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
    let rows = format!("{:?} {:?}", store.operation(id).unwrap(), store.items(id).unwrap());
    store.close().unwrap();
    rows
}

fn record(fx: &Fixture, id: &OperationId) -> OperationRecord {
    let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
    let record = store.operation(id).unwrap().unwrap();
    store.close().unwrap();
    record
}

fn receipts(fx: &Fixture) -> Vec<(String, u32, String)> {
    let conn = connection(&fx.database());
    let mut statement = conn
        .prepare("SELECT operation_id, registration_round, reply FROM native_registration_receipts ORDER BY operation_id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

/// Writes round 1 over every member of `id` in `phase`, under [`PERMIT`],
/// as a generic issue before L2 recorded it, and with `reply` its receipt.
fn issued(fx: &Fixture, id: &OperationId, phase: &str, permit: &str, reply: Option<&str>) {
    let mut batch = format!(
        "UPDATE native_operation_items SET registered_round = 1 WHERE operation_id = '{id}';
         UPDATE native_operations SET phase = '{phase}', registration_round = 1, permit_token = '{permit}'
             WHERE operation_id = '{id}';",
        id = id.as_str()
    );
    if let Some(reply) = reply {
        batch.push_str(&format!(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
                 VALUES ('{}', 1, '{permit}', '{reply}', 1);",
            id.as_str()
        ));
    }
    connection(&fx.database()).execute_batch(&batch).unwrap();
}

/// An Archive operation of three applied publications of project 7 whose
/// third member records a category deletion's context: contradictory
/// category evidence beyond the two members identification reads whole.
fn contradictory_archive(fx: &Fixture, n: u8) -> OperationId {
    let id = OperationId::parse(&format!("{n:032x}")).unwrap();
    let mut store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
    store
        .write(|w| {
            w.insert_operation(&NewOperation {
                id: id.clone(),
                label: ARCHIVE_LABEL.to_owned(),
                project_id: Some(7),
                root_label: "projects".to_owned(),
                private_dir: durable::private_dir(&id),
                registration_context: None,
            })?;
            w.advance(&id, Phase::Preparing, Phase::Executing)?;
            for ordinal in 0..3u32 {
                w.insert_item(
                    &id,
                    &NewItem {
                        ordinal,
                        effect: Effect::Publish,
                        path: format!("out/a{ordinal}.cbz"),
                        source_path: None,
                        registration_context: (ordinal == 2).then(|| historical(40, "x-wm")),
                    },
                )?;
                w.admit_item(&id, ordinal)?;
                w.record_item(
                    &id,
                    ordinal,
                    &ItemOutcome {
                        state: ItemState::Applied,
                        stage_name: None,
                        stage_length: None,
                        retained_slot: None,
                        retained_kind: None,
                        pending: true,
                        detail: None,
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
    id
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// K4: the session's own recovery enters this generation's category and
/// generated operations as a check does, each alone and as a child of a job
/// that holds no grant. What the records authorize settles with nobody asking;
/// evidence that contradicts itself is withheld and not attempted again.
#[test]
fn the_sessions_own_recovery_settles_native_operations_without_a_client() {
    let fx = Fixture::new();
    for (id, slug) in [(40, "m-wm"), (42, "h-commit")] {
        fx.category(id, slug, true);
    }
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let interrupted = interrupted_capture(&mut store, &scope, versioned(40, "m-wm"), "m-wm", false);
    let committed = interrupted_capture(&mut store, &scope, historical(42, "h-commit"), "h-commit", false);
    store.write(|w| crate::recovery::classify_items(w, &committed)).unwrap();
    issued(&fx, &committed, "registering", PERMIT, Some(r#"{"deleted":1}"#));
    connection(&fx.database()).execute("DELETE FROM project_asset_categories WHERE id = 42", []).unwrap();
    store.close().unwrap();
    drop(scope);
    let contradictory = contradictory_archive(&fx, 9);
    issued(&fx, &contradictory, "registering", PERMIT, None);

    let engine = engine_with_writer(&fx.database());
    let composition = production(&fx);
    let reads = Arc::new(crate::reads::Reads::start(&fx.database(), GENERATION, Arc::clone(engine.resources())).unwrap());
    let mut driven = crate::recovery::automatic::tests::Driven::new(&engine, &reads, &composition);
    driven.until("both deletions settle", || {
        [&interrupted, &committed].into_iter().all(|id| record(&fx, id).phase == Phase::Settled)
    });
    assert!(!fx.category_exists(40), "registered by its own settlement");
    driven.rest(2);
    let (attempts, kept) = (driven.entered().len(), rows(&fx, &contradictory));
    assert!(driven.entered().iter().all(|entered| *entered == (7, 1)), "{:?}", driven.entered());
    assert_ne!(record(&fx, &contradictory).phase, Phase::Settled);
    driven.rest(5);
    assert_eq!((driven.entered().len(), rows(&fx, &contradictory)), (attempts, kept), "{:?}", driven.lines());
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_eq!(engine.summary().running, 0);
}

/// Findings 2 and 3, N1, N3, through the recovery job itself. "Check again"
/// enters each of this generation's category deletions as its settlement:
/// a versioned deletion whose project directory's marker names another
/// owner is withheld before anything of it changes (its interrupted
/// capture is not even classified), and its retry and disposal are
/// refused; a historical deletion's committed receipt settles it. With the
/// marker restored, the same deletion is classified, inspected, registered
/// and cleaned up; one admitted but never recorded stays unresolved and
/// protected with no round; a preparation that recorded no member is
/// identified as the deletion it is and its private directory cleared.
#[test]
fn recovery_jobs_settle_withhold_and_refuse_category_deletions_by_their_records() {
    let fx = Fixture::new();
    for (id, slug) in [(40, "m-wm"), (41, "a-wm"), (42, "h-commit"), (43, "p-wm")] {
        fx.category(id, slug, true);
    }
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let mismatched = interrupted_capture(&mut store, &scope, versioned(40, "m-wm"), "m-wm", false);
    let (admitted, mut executing, dir) = begin(&mut store, &scope, versioned(41, "a-wm"), "a-wm");
    executing.admit_next(1);
    drop((executing, dir));
    let committed = interrupted_capture(&mut store, &scope, historical(42, "h-commit"), "h-commit", false);
    store.write(|w| crate::recovery::classify_items(w, &committed)).unwrap();
    issued(&fx, &committed, "registering", PERMIT, Some(r#"{"deleted":1}"#));
    connection(&fx.database()).execute("DELETE FROM project_asset_categories WHERE id = 42", []).unwrap();
    drop(scope);

    // The project directory's marker names another owner than the one the
    // deletions recorded, though the catalogue still holds theirs.
    let marker = fx.scratch.path.join("projects/7-p/.creatorcrate-owner");
    std::fs::write(&marker, format!("creatorcrate-owner/1 {}\n", "f".repeat(64))).unwrap();
    let (before, unrecorded) = (rows(&fx, &mismatched), rows(&fx, &admitted));
    let engine = engine_with_writer(&fx.database());
    let composition = production(&fx);
    let summary = check(&composition, &engine);
    assert!(summary["entries"]["entered"].as_u64().unwrap() >= 3, "{summary}");
    assert_eq!(rows(&fx, &mismatched), before, "nothing classified before the marker named the owner");
    assert_eq!(rows(&fx, &admitted), unrecorded);
    assert!(fx.category_exists(40) && fx.category_exists(41));
    assert_eq!(record(&fx, &committed).phase, Phase::Settled, "the committed receipt settles it");
    assert_eq!(receipts(&fx), [(committed.as_str().to_owned(), 1, r#"{"deleted":1}"#.to_owned())]);

    let (_, retry) = recover(&composition, &engine, json!({ "action": "retry_registration", "operation_id": mismatched.as_str() }));
    assert!(refused(&retry, "never requested again"), "{retry}");
    let dispose = json!({ "action": "dispose", "operation_id": mismatched.as_str(), "ordinal": 0, "mode": "empty_directory" });
    let (_, disposal) = recover(&composition, &engine, dispose);
    assert!(refused(&disposal, "marker"), "{disposal}");
    assert_eq!(rows(&fx, &mismatched), before, "a refused retry or disposal changes nothing");

    // The marker names the owner again; a preparation interrupted before its
    // intent was recorded is found beside them.
    std::fs::write(&marker, format!("creatorcrate-owner/1 {OWNER}\n")).unwrap();
    let scope = fx.scope();
    let preparing = store.write(|w| w.random_operation_id()).unwrap();
    let (prepared, dir) = durable::prepare_unsupervised(
        &mut store,
        &scope,
        OperationSpec { id: preparing.clone(), label: LABEL.to_owned(), registration_context: Some(versioned(43, "p-wm")) },
        WORKSPACE_BYTES,
    )
    .unwrap();
    drop((prepared, dir));
    drop(scope);
    let private = fx.scratch.path.join("native").join(durable::private_dir(&preparing));
    assert!(private.is_dir());
    assert!(store.identified(&preparing).unwrap().unwrap().versioned(), "identified with no member");

    check(&composition, &engine);
    assert_eq!(record(&fx, &mismatched).phase, Phase::Settled);
    assert!(!fx.category_exists(40) && !fx.path("m-wm").exists(), "classified, inspected, registered, disposed of");
    let left = record(&fx, &admitted);
    assert_eq!((left.phase, left.registration_round), (Phase::Attention, 0), "no round for an unobserved capture");
    assert!(store.items(&admitted).unwrap()[0].pending, "still protected");
    assert!(fx.category_exists(41) && fx.path("a-wm").is_dir());
    assert_eq!(record(&fx, &preparing).phase, Phase::Settled);
    assert!(!private.exists(), "the preparation's private directory is cleared");
    assert!(fx.category_exists(43) && fx.path("p-wm").is_dir(), "a preparation registers nothing");
    let (_, retry) = recover(&composition, &engine, json!({ "action": "retry_registration", "operation_id": admitted.as_str() }));
    assert!(refused(&retry, "never requested again"), "{retry}");
    assert_eq!(receipts(&fx).len(), 2);
    assert!(engine.join().settled());
    assert!(engine.owned_operations(GENERATION).is_empty());
    store.close().unwrap();
}

/// A deletion whose round was refused is put back by recovery. Its capture,
/// released before, is protected again for that, and a scan under way is told.
#[test]
fn a_refused_deletion_put_back_renews_its_protection_and_tells_a_scan() {
    let fx = Fixture::new();
    fx.category(40, "r-wm", true);
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let id = interrupted_capture(&mut store, &scope, versioned(40, "r-wm"), "r-wm", false);
    store.write(|w| crate::recovery::classify_items(w, &id)).unwrap();
    drop(scope);
    issued(&fx, &id, "attention", PERMIT, None);
    connection(&fx.database())
        .execute("UPDATE native_operation_items SET state = 'applied', pending = 0 WHERE operation_id = ?1", [id.as_str()])
        .unwrap();
    assert!(!fx.path("r-wm").exists());
    let watch = store.watch_holds(7, "projects", 4096).unwrap();
    let engine = engine_with_writer(&fx.database());
    let summary = check(&production(&fx), &engine);
    assert!(fx.path("r-wm").is_dir() && fx.category_exists(40), "{summary}");
    let mut told = Vec::new();
    assert!(watch.visit(|path| {
        told.push(path.to_owned());
        true
    }));
    assert!(!told.is_empty() && told.iter().all(|path| path == "r-wm"), "{told:?}");
    assert_eq!((record(&fx, &id).phase, fx.pending()), (Phase::Settled, 0));
    assert!(engine.join().settled());
    store.close().unwrap();
}

/// N2 / RC-02 Finding 3: an Archive operation that records a category
/// deletion's context on its third member is malformed category evidence.
/// No generic entry issues, registers, requests again or disposes of
/// anything of it, at the persistence boundary or through the recovery
/// job, while a receipt it already holds is still recognized as committed.
/// A generic operation keeps the generic issue.
#[test]
fn contradictory_category_evidence_on_a_later_member_is_never_registered_retried_or_disposed_of() {
    let fx = Fixture::new();
    fx.category(40, "x-wm", true);
    let registering = contradictory_archive(&fx, 1);
    issued(&fx, &registering, "registering", PERMIT, None);
    let attention = contradictory_archive(&fx, 2);
    issued(&fx, &attention, "attention", PERMIT, None);
    let committed = contradictory_archive(&fx, 3);
    issued(&fx, &committed, "registering", PERMIT, Some("{}"));
    let unissued = contradictory_archive(&fx, 4);
    let mut store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
    assert!(matches!(store.identified(&registering).unwrap(), Some(Identified::Malformed(_))));

    let request = |id: &OperationId| RegistrationRequest {
        operation_id: id.clone(),
        generation: GENERATION.to_owned(),
        round: 1,
        permit_token: PERMIT.to_owned(),
    };
    let malformed = |result: Result<_, PersistenceError>| {
        matches!(result, Err(PersistenceError::Conflict(ref why)) if why.contains("malformed category deletion evidence"))
    };
    assert!(malformed(store.write(|w| w.register_generated(&request(&registering), Phase::Cleanup).map(|_| ()))));
    assert!(malformed(store.write(|w| w.issue_registration(&unissued).map(|_| ()))));
    assert!(malformed(store.write(|w| w.retry_registration(&attention).map(|_| ()))));
    let standing = store.write(|w| w.reattempt_standing(&attention)).unwrap();
    assert!(matches!(standing, Reattempt::Ineligible(Standing::Unauthorized { .. })), "{standing:?}");
    let scope = fx.scope();
    let disposal = crate::recovery::dispose(
        &mut store,
        &scope,
        &attention,
        0,
        DisposalMode::File,
        &disposition,
        WORKSPACE_BYTES,
        &mut || Flow::Continue,
    );
    assert!(matches!(&disposal, Err(durable::DurableError::Refused(why)) if why.contains("malformed")), "{disposal:?}");
    drop(scope);
    // Recognizing a committed receipt is not a new registration.
    let replayed = store.write(|w| w.register_generated(&request(&committed), Phase::Cleanup)).unwrap();
    assert!(matches!(replayed, Registered::Committed { replayed: true, .. }), "{replayed:?}");
    let before: Vec<String> = [&registering, &attention, &unissued].iter().map(|id| rows(&fx, id)).collect();

    let engine = engine_with_writer(&fx.database());
    let composition = production(&fx);
    check(&composition, &engine);
    let (_, retry) = recover(&composition, &engine, json!({ "action": "retry_registration", "operation_id": attention.as_str() }));
    assert!(refused(&retry, "malformed"), "{retry}");
    let dispose = json!({ "action": "dispose", "operation_id": attention.as_str(), "ordinal": 0, "mode": "file" });
    let (_, disposal) = recover(&composition, &engine, dispose);
    assert!(refused(&disposal, "malformed"), "{disposal}");
    let after: Vec<String> = [&registering, &attention, &unissued].iter().map(|id| rows(&fx, id)).collect();
    assert_eq!(after, before, "left exactly as it is");
    assert_eq!(receipts(&fx), [(committed.as_str().to_owned(), 1, "{}".to_owned())], "only the committed receipt");
    assert!(engine.join().settled());

    // A generic operation of the same shape, without the context, keeps the
    // generic issue.
    let generic = contradictory_archive(&fx, 5);
    connection(&fx.database())
        .execute(
            "UPDATE native_operation_items SET registration_context = NULL WHERE operation_id = ?1",
            [generic.as_str()],
        )
        .unwrap();
    assert_eq!(store.identified(&generic).unwrap(), Some(Identified::Generic));
    assert!(store.write(|w| w.issue_registration(&generic)).unwrap().is_some());
    store.close().unwrap();
}

/// L2-D1, live: something that reaches the directory after its lookup and
/// before its captured inspection makes it nonempty in its slot. The round
/// is issued and closed together, so no actionable permit exists; the row
/// is kept, no receipt is written, and the shared cleanup restores the
/// directory with what reached it.
#[test]
fn a_directory_reached_once_captured_is_never_registered_and_is_restored() {
    let fx = Fixture::new();
    fx.category(40, "late-wm", true);
    on_capture("late-wm", |retained| std::fs::write(retained.join("late.png"), b"late").unwrap());
    let engine = engine_with_writer(&fx.database());
    let id = submit_deletion(&fx.composition, &engine, 1, 40, "late-wm");
    let outcome = deletion(&terminal(&engine, id));
    assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("not_empty")), "{outcome}");
    assert!(fx.category_exists(40), "the row is kept");
    assert_eq!(std::fs::read(fx.path("late-wm/late.png")).unwrap(), b"late", "restored with what reached it");
    assert!(receipts(&fx).is_empty());
    let operation = record(&fx, &OperationId::parse(outcome["operation_id"].as_str().unwrap()).unwrap());
    assert_eq!(operation.permit_token.as_deref(), Some(CLOSED_PERMIT), "issued and closed together");
    assert_eq!(operation.phase, Phase::Settled);
    assert_eq!(fx.pending(), 0);
    assert!(engine.join().settled());
}

/// SQLite's single writer, live: while another connection holds the write
/// lock, the deletion's eligibility transition waits for it without a
/// worker (one execution thread runs other work meanwhile), the capture is
/// not issued again, and once the lock is released the deletion completes.
#[test]
fn a_deletion_waiting_for_the_database_writer_holds_no_worker_and_captures_once() {
    let fx = Fixture::new();
    fx.category(40, "w-wm", true);
    let engine = Arc::new(
        Engine::new(crate::jobs::Limits {
            execution_threads: 1,
            specification_bytes: 1 << 20,
            affected_paths: 100,
            ..crate::jobs::Limits::QUALIFICATION
        })
        .unwrap(),
    );
    engine.start_writer(&fx.database(), GENERATION).unwrap();
    let (locked, lock) = mpsc::channel::<rusqlite::Connection>();
    let database = fx.database();
    at_eligibility("w-wm", move || {
        let blocker = connection(&database);
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        locked.send(blocker).unwrap();
    });
    let id = submit_deletion(&fx.composition, &engine, 1, 40, "w-wm");
    let blocker = lock.recv_timeout(WAIT).unwrap();
    assert!(!fx.path("w-wm").exists(), "captured before the writer was held");
    let other = engine.submit(2, "other", Work::Test(Box::new(|_: &Execution<'_>| Ok(())))).unwrap().id;
    assert_eq!(terminal(&engine, other).state, JobState::Succeeded, "the only worker is free");
    assert_eq!(engine.status(id).unwrap().state, JobState::Running, "still waiting for the writer");
    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    let outcome = deletion(&terminal(&engine, id));
    assert_eq!((outcome["outcome"].as_str(), outcome["directory"].as_str()), (Some("deleted"), Some("captured")), "{outcome}");
    let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
    let operation = OperationId::parse(outcome["operation_id"].as_str().unwrap()).unwrap();
    assert_eq!(store.items(&operation).unwrap().len(), 1, "one capture");
    store.close().unwrap();
    assert!(!fx.category_exists(40));
    assert!(engine.join().settled());
}

/// F9: the capture's outcome is recorded, then its eligibility transition
/// fails for good. The physical outcome stays what the records hold (the
/// directory captured), and only the registration is reported unresolved;
/// recovery, through the recovery job, then completes it from the records.
#[test]
fn a_recorded_capture_whose_eligibility_fails_reports_its_registration_unresolved() {
    let fx = Fixture::new();
    fx.category(40, "f-wm", true);
    let database = fx.database();
    at_eligibility("f-wm", move || {
        connection(&database)
            .execute_batch(
                "CREATE TRIGGER refuse_eligibility BEFORE UPDATE OF phase ON native_operations
                 WHEN OLD.phase = 'executing'
                 BEGIN SELECT RAISE(ABORT, 'the eligibility is refused'); END;",
            )
            .unwrap();
    });
    let engine = engine_with_writer(&fx.database());
    let composition = production(&fx);
    let id = submit_deletion(&fx.composition, &engine, 1, 40, "f-wm");
    let outcome = deletion(&terminal(&engine, id));
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["phase"].as_str()),
        (Some("unregistered"), Some("captured"), Some("executing")),
        "{outcome}"
    );
    assert!(outcome["failure"].as_str().unwrap().contains("eligibility"), "{outcome}");
    assert!(fx.category_exists(40) && !fx.path("f-wm").exists());
    connection(&fx.database()).execute_batch("DROP TRIGGER refuse_eligibility").unwrap();
    check(&composition, &engine);
    assert!(!fx.category_exists(40));
    assert_eq!(fx.pending(), 0);
    assert!(engine.join().settled());
}

/// Submits a reader of `path` beneath project 7's directory and returns its
/// job, the signal that it holds its read, and its release.
fn reading(fx: &Fixture, engine: &Engine, submission: u64, path: &'static str) -> (u64, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (held_tx, held) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let reader = Reading {
        footprint: Arc::new(Read { path, names: fx.scope().names(), released: AtomicBool::new(false) }),
        held: held_tx,
        release: released,
    };
    let id = engine.submit_gated(submission, "7", Work::Continuation(Box::new(reader))).unwrap().id;
    let token = waiting_token(engine, id);
    engine.proceed(id, &token, Some(Declared { bytes: 2, paths: 1 }), 0, b"{}", true).unwrap();
    (id, held, release)
}

/// EA-14 for the category capture: a live read beneath the directory
/// excludes its vacating, and a held vacating claim excludes a later read
/// beneath it; in both orders the other side waits holding no worker, and
/// an unrelated deletion is not excluded meanwhile.
#[test]
fn a_reader_beneath_the_directory_and_its_vacating_exclude_each_other_in_either_order() {
    let fx = Fixture::new();
    for (id, slug) in [(40, "r-read"), (41, "r-free"), (42, "r-held"), (43, "r-other")] {
        fx.category(id, slug, true);
    }
    let engine = engine_with_writer(&fx.database());

    // The read first: the capture waits for its claim.
    let (reader, held, release) = reading(&fx, &engine, 1, "r-read/inner.png");
    held.recv_timeout(WAIT).unwrap();
    let blocked = submit_deletion(&fx.composition, &engine, 2, 40, "r-read");
    wait_until("the capture never waited for its claim", || engine.authority_waiters().0 == 1);
    assert!(fx.path("r-read").is_dir(), "nothing vacated beneath the read");
    let free = submit_deletion(&fx.composition, &engine, 3, 41, "r-free");
    assert_eq!(deletion(&terminal(&engine, free))["outcome"], "deleted", "an unrelated deletion goes on");
    assert_eq!(engine.status(blocked).unwrap().state, JobState::Running);
    release.send(()).unwrap();
    assert_eq!(terminal(&engine, reader).state, JobState::Succeeded);
    assert_eq!(deletion(&terminal(&engine, blocked))["outcome"], "deleted");

    // The claim first: held from the capture until the job ends.
    let (entered, holding) = mpsc::channel::<()>();
    let (resume, wait) = mpsc::channel::<()>();
    at_eligibility("r-held", move || {
        entered.send(()).unwrap();
        wait.recv_timeout(WAIT).unwrap();
    });
    let claimed = submit_deletion(&fx.composition, &engine, 4, 42, "r-held");
    holding.recv_timeout(WAIT).unwrap();
    let (late, late_held, late_release) = reading(&fx, &engine, 5, "r-held/inner.png");
    assert!(late_held.recv_timeout(Duration::from_millis(300)).is_err(), "the read waits for the held claim");
    let other = submit_deletion(&fx.composition, &engine, 6, 43, "r-other");
    assert_eq!(deletion(&terminal(&engine, other))["outcome"], "deleted", "an unrelated deletion goes on");
    resume.send(()).unwrap();
    assert_eq!(deletion(&terminal(&engine, claimed))["outcome"], "deleted");
    late_held.recv_timeout(WAIT).unwrap();
    late_release.send(()).unwrap();
    assert_eq!(terminal(&engine, late).state, JobState::Succeeded);
    assert!(engine.join().settled());
}

/// The records-only Recovery Details of project 7.
fn details(composition: &Arc<Composition>, fx: &Fixture, engine: &Engine) -> Value {
    let session = recovery_job::Session { composition, engine };
    let fields = json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false } });
    let read = session.view(fields.as_object().unwrap()).unwrap();
    let store = Store::open_reader(&fx.database(), GENERATION).unwrap();
    let reply = store.read(read).unwrap().unwrap();
    store.close().unwrap();
    reply
}

fn entry<'v>(view: &'v Value, id: &OperationId) -> &'v Value {
    view["page"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["operation_id"] == id.as_str())
        .unwrap_or_else(|| panic!("{id:?} is not listed: {view}"))
}

fn offers(entry: &Value, action: &str) -> bool {
    entry["actions"].as_array().unwrap().iter().any(|offered| offered == action)
}

/// N5: Recovery Details offers, from the records alone, only what a
/// category deletion's recorded binding still authorizes. A versioned
/// deletion offers its restoration and disposal while the catalogue holds
/// its original directory and ownership, and neither once it does not,
/// still offering "Check again"; the disposal itself, requested anyway, is
/// refused by its own validation. A historical deletion never offers a
/// restoration, while its committed receipt still offers the disposal of
/// its retained directory.
#[test]
fn recovery_details_offer_only_what_the_recorded_binding_authorizes() {
    let fx = Fixture::new();
    for (id, slug) in [(40, "v-closed"), (41, "v-done"), (42, "h-done"), (43, "h-closed")] {
        fx.category(id, slug, true);
    }
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let closed = interrupted_capture(&mut store, &scope, versioned(40, "v-closed"), "v-closed", true);
    assert_eq!(store.write(|w| w.complete_category(&closed, Eligibility::NotEmpty)).unwrap(), Completed::Closed);
    let done = interrupted_capture(&mut store, &scope, versioned(41, "v-done"), "v-done", false);
    let Completed::Registering(request) = store.write(|w| w.complete_category(&done, Eligibility::Empty)).unwrap() else {
        panic!("issued")
    };
    store.write(|w| w.register_category(&request, Phase::Cleanup)).unwrap();
    let historical_done = interrupted_capture(&mut store, &scope, historical(42, "h-done"), "h-done", false);
    store.write(|w| crate::recovery::classify_items(w, &historical_done)).unwrap();
    issued(&fx, &historical_done, "cleanup", PERMIT, Some(r#"{"deleted":1}"#));
    let historical_closed = interrupted_capture(&mut store, &scope, historical(43, "h-closed"), "h-closed", false);
    store.write(|w| crate::recovery::classify_items(w, &historical_closed)).unwrap();
    issued(&fx, &historical_closed, "cleanup", CLOSED_PERMIT, None);
    drop(scope);
    let engine = engine_with_writer(&fx.database());
    let composition = production(&fx);

    let view = details(&composition, &fx, &engine);
    assert_eq!(entry(&view, &closed)["items"][0]["restorable"], true, "{view}");
    assert_eq!(entry(&view, &done)["items"][0]["disposable"], true, "{view}");
    assert!(offers(entry(&view, &done), "dispose"), "{view}");
    assert_eq!(entry(&view, &historical_done)["items"][0]["disposable"], true, "{view}");
    assert_eq!(entry(&view, &historical_done)["items"][0]["restorable"], false, "{view}");
    assert_eq!(entry(&view, &historical_closed)["items"][0]["restorable"], false, "{view}");

    // The catalogue no longer holds the ownership the deletions recorded.
    connection(&fx.database())
        .execute("UPDATE project_directory_ownership SET token = ?1 WHERE project_id = 7", ["e".repeat(64)])
        .unwrap();
    let view = details(&composition, &fx, &engine);
    for id in [&closed, &done] {
        let listed = entry(&view, id);
        assert_eq!(listed["items"][0]["restorable"], false, "{listed}");
        assert_eq!(listed["items"][0]["disposable"], false, "{listed}");
        assert!(!offers(listed, "dispose") && offers(listed, "check_again"), "{listed}");
        assert_eq!(listed["phase"], "cleanup", "still listed as it is: {listed}");
    }
    assert_eq!(entry(&view, &historical_done)["items"][0]["disposable"], true, "{view}");
    let dispose = json!({ "action": "dispose", "operation_id": done.as_str(), "ordinal": 0, "mode": "empty_directory" });
    let (_, refusal) = recover(&composition, &engine, dispose);
    assert!(refused(&refusal, "ownership"), "{refusal}");
    assert!(engine.join().settled());
    store.close().unwrap();
}
