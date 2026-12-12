//! The writer-owned registration (`crate::generated::registration`) receiving
//! the actual registration-ready state of the shared physical execution,
//! itself fed by the actual resumable Archive staging: real staged archives,
//! real publication and replacement in the project directory, and real
//! SQLite with the application's schema through the session's write owner.
//! Its successor here is a test boundary that reports the owned registration
//! result and gives the operation up, as an isolated verification ends:
//! nothing restores, disposes of or removes anything after the registration,
//! and the existing recovery job then interprets the durable state it left.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::archive::resumable::publishing;
use crate::generated::registration::{Register, Registration, Settlement, registering};
use crate::generated::resumable::{Action, Physical, Point, Probe, Registrar};
use crate::jobs::WriteView;
use crate::persistence::generated::Registered;
use crate::persistence::records::{ItemRecord, ItemState};
use crate::persistence::{Failure, PersistenceError};

/// What the registration's successor received.
#[derive(Debug)]
struct Received {
    kind: &'static str,
    settlement: Settlement,
    physical: Physical,
    outputs: Vec<OutputState>,
    operation: String,
    /// Whether the job still owned the operation, and held its directory.
    owned: bool,
    directory: bool,
    request: Need,
    retained: Need,
    /// Whether a stop was requested of the job by then.
    stopped: bool,
}

/// The test's successor of the registration: it reports what it received
/// and gives the operation, its ownership and every reservation up.
struct Boundary {
    registration: Option<Registration>,
    sender: Sender<Received>,
}

impl Continuation for Boundary {
    fn kind(&self) -> &'static str {
        "archive_registered"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        if !matches!(completion, Completion::Resumed) {
            return Next::Done(Err(format!("the boundary resumed with {completion:?}")));
        }
        let Some(registration) = self.registration.take() else {
            return Next::Done(Err("nothing was handed over".to_owned()));
        };
        let operation = registration.operation.id().as_str().to_owned();
        let received = Received {
            kind: registration.kind.operation,
            settlement: registration.settlement,
            physical: registration.physical,
            outputs: registration.outputs.iter().map(|output| output.state).collect(),
            owned: registration.operation.owns(registration.operation.generation(), &operation),
            directory: registration.operation.area().is_some(),
            operation,
            request: registration.request.holds(Resource::DatabaseRequests),
            retained: registration.retained.holds(Resource::Outcomes),
            stopped: execution.stop_requested(),
        };
        drop(registration.operation.close());
        drop((registration.request, registration.retained));
        self.sender.send(received).unwrap();
        Next::Done(Ok(()))
    }
}

fn boundary(sender: Sender<Received>) -> crate::generated::registration::Successor {
    Box::new(move |registration| {
        Box::new(Boundary {
            registration: Some(registration),
            sender,
        })
    })
}

fn observing(at: impl FnMut(Point, &Execution<'_>, &crate::durable::resumable::Operation) -> Action + Send + 'static) -> Probe {
    Probe {
        at: Box::new(at),
        decide: None,
    }
}

/// A probe that counts the issued calls.
fn counting() -> (Probe, Arc<AtomicUsize>) {
    let issued = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&issued);
    let probe = observing(move |point, _, _| {
        if matches!(point, Point::Issued(_)) {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        Action::Continue
    });
    (probe, issued)
}

/// Stages `specification` (its catalogue expectations recorded first),
/// executes what it staged and hands the registration-ready state to
/// `registrar`.
fn submit(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    registrar: Registrar,
    probe: Option<Probe>,
) -> u64 {
    catalogue(fx, specification);
    let successor: Successor = match probe {
        None => publishing(registrar),
        Some(probe) => Box::new(move |staged: Staged| Box::new(staged.publication(registrar).probed(probe))),
    };
    submit_resumable(engine, fx, codec, submission, specification, successor)
}

/// [`submit`] with the writer-owned registration reporting at the boundary.
fn registered(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    probe: Option<Probe>,
) -> (u64, Receiver<Received>) {
    let (sender, received) = mpsc::channel();
    let id = submit(engine, fx, codec, submission, specification, registering(boundary(sender)), probe);
    (id, received)
}

fn items(fx: &Staging7, operation: &str) -> Vec<ItemRecord> {
    fx.store().items(&OperationId::parse(operation).unwrap()).unwrap()
}

/// `(effect, state, pending)` of every item, in order.
fn states(fx: &Staging7, operation: &str) -> Vec<(Effect, ItemState, bool)> {
    items(fx, operation).iter().map(|item| (item.effect, item.state, item.pending)).collect()
}

fn read(fx: &Staging7, path: &str) -> Option<Vec<u8>> {
    std::fs::read(fx.project().join(path)).ok()
}

fn connection(fx: &Staging7) -> rusqlite::Connection {
    rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap()
}

/// `(id, path, sha256, size)` of every generated artifact row.
fn artifacts(fx: &Staging7) -> Vec<(i64, String, String, i64)> {
    let conn = connection(fx);
    let mut statement = conn
        .prepare("SELECT id, relative_path, sha256, size_bytes FROM generated_artifacts ORDER BY id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// `(operation, round, permit)` of every registration receipt.
fn receipts(fx: &Staging7) -> Vec<(String, u32, String)> {
    let conn = connection(fx);
    let mut statement = conn
        .prepare("SELECT operation_id, registration_round, permit_token FROM native_registration_receipts ORDER BY rowid")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// `(operation, round, permit, reason)` of every recorded refusal.
fn refusals(fx: &Staging7) -> Vec<(String, u32, String, String)> {
    let conn = connection(fx);
    let mut statement = conn
        .prepare("SELECT operation_id, registration_round, permit_token, reason FROM native_registration_refusals ORDER BY rowid")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn retained(items: usize) -> Need {
    Need::new(items, items as u64 * crate::durable::RECORDED_ITEM_BYTES)
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// The round the completion fixed.
fn round(received: &Received) -> &crate::persistence::registration::RegistrationRequest {
    match &received.physical {
        Physical::Finished {
            registration: Some(request),
            ..
        } => request,
        other => panic!("no round was fixed: {other:?}"),
    }
}

/// A failure of the database that attempting again does not address and
/// that concerns this operation alone: an unexpected internal constraint.
fn persistent() -> PersistenceError {
    PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_CHECK),
        Some("injected persistent failure".to_owned()),
    ))
}

/// §21: the actual staging result is published and replaced, the completion
/// fixes the first round, and the registration-ready state is registered by
/// the session's write owner as one transaction: both catalogue rows, the
/// receipt under the round's permit and the round's settlement (to
/// `cleanup`). The result reaches the successor with the operation still
/// owned, its directory held, the request unit and the retained incumbent's
/// outcome. Nothing physical is repeated or undone, every member's
/// protection and the captured incumbent are as the execution left them,
/// and the same request through the shared transaction registers nothing
/// again. The existing recovery then completes the cleanup from the receipt
/// alone.
#[test]
fn the_ready_state_is_registered_once_through_the_write_owner_and_handed_on() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let engine = staging_engine(&fx, 2);
    let (probe, issued) = counting();
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, Some(probe));
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert_eq!(
        received.settlement,
        Settlement::Committed {
            reply: crate::persistence::generated::committed_reply(2, 2),
            replayed: false
        }
    );
    let request = round(&received).clone();
    assert_eq!(
        received.physical,
        Physical::Finished {
            registration: Some(request.clone()),
            after_registration: Phase::Cleanup
        }
    );
    assert_eq!(received.kind, "archive_create");
    assert_eq!(received.outputs, [OutputState::Published, OutputState::Replaced]);
    assert!(received.owned && received.directory && !received.stopped);
    assert_eq!((received.request, received.retained), (Need::count(1), retained(1)));
    assert_eq!(issued.load(Ordering::SeqCst), 2, "each archive's call was issued once");
    assert_eq!(fx.calls(), two_plan_calls(&members), "the staging's codec runs, once each");

    // One transaction: rows, receipt and settlement.
    assert_eq!(receipts(&fx), [(received.operation.clone(), 1, request.permit_token.clone())]);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    let (cbz, sevenz) = (container(&members[0]), container(&members[1]));
    let registered = artifacts(&fx);
    let row = |path: &str| registered.iter().find(|row| row.1 == path).cloned().unwrap();
    assert_eq!(row("out/set_jpg_q80.cbz").2, sha256(&cbz));
    assert_eq!(row("out/set_jpg_q80.cbz").3, cbz.len() as i64);
    assert_eq!((row("set_webp_q90.7z").0, row("set_webp_q90.7z").2), (catalogued[0].0, sha256(&sevenz)));
    assert_eq!(registered.len(), 2);

    // Nothing after the registration: every member still protected, the
    // captured incumbent kept in its slot, the published bytes in place.
    assert_eq!(
        states(&fx, &received.operation),
        [
            (Effect::Publish, ItemState::Applied, true),
            (Effect::Capture, ItemState::Applied, true),
            (Effect::Replace, ItemState::Applied, true),
        ]
    );
    let slot = items(&fx, &received.operation)[1].retained_slot.clone().unwrap();
    let slot_path = fx.scratch.path.join("native").join(format!("op-{}", received.operation)).join(&slot);
    assert_eq!(std::fs::read(slot_path.join("set_webp_q90.7z")).unwrap(), b"the archive CreatorCrate published");
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), cbz);
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), sevenz);
    let stats = engine.writer_stats().unwrap();
    assert_eq!((stats.deferred, stats.failed), (0, 0));

    // Exact replay through the shared transaction registers nothing.
    let replayed = fx.store().register_generated(&request, Phase::Cleanup).unwrap();
    assert!(matches!(replayed, Registered::Committed { replayed: true, .. }), "{replayed:?}");
    assert_eq!(artifacts(&fx), registered);
    assert_eq!(receipts(&fx).len(), 1);

    // The existing recovery settles from the receipt: it disposes of the
    // superseded incumbent and registers nothing again.
    let project = files(&fx.project());
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(!slot_path.exists());
    assert_eq!(files(&fx.project()), project);
    assert_eq!(artifacts(&fx), registered);
    assert_eq!(receipts(&fx).len(), 1);
    assert!(engine.join().settled());
}

/// The successor of a result-bearing registration: it changes the catalogue
/// first (a later user edit), then reports what the job's report ownership
/// received, and gives the operation and its result up.
struct Delivered {
    registration: Option<Registration>,
    database: std::path::PathBuf,
    sender: Sender<(Settlement, Option<Option<crate::persistence::generated::Captured>>)>,
}

impl Continuation for Delivered {
    fn kind(&self) -> &'static str {
        "archive_registered"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        let Some(registration) = self.registration.take() else {
            return Next::Done(Err("nothing was handed over".to_owned()));
        };
        let conn = rusqlite::Connection::open(&self.database).unwrap();
        conn.execute("UPDATE generated_artifacts SET relative_path = 'moved/' || relative_path", []).unwrap();
        conn.execute("DELETE FROM generated_artifacts WHERE id = (SELECT min(id) FROM generated_artifacts)", []).unwrap();
        let identities = execution.report_identities();
        execution.forgo_result();
        drop(registration.operation.close());
        drop((registration.request, registration.retained));
        self.sender.send((registration.settlement, identities)).unwrap();
        Next::Done(Ok(()))
    }
}

/// REG-05 (RESUME3-C1 B1): a result-bearing Archive's registration, through
/// the real write owner and the production registration continuation,
/// delivers its original registered identities to the job's report
/// ownership exactly as the registration recorded them (full width, role and
/// ordinal), both live and when its confirmation was lost and the committed
/// round is read again; a later catalogue change or deletion does not reach
/// them, and nothing is read from the catalogue to form them.
#[test]
fn a_result_bearing_registration_delivers_its_original_identities() {
    use crate::persistence::generated::Captured;
    let before = writes_before_registration();
    for lose in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = Engine::new(staging_limits(2)).unwrap();
        let mut store = Store::open_writer(&fx.scratch.path.join("app.db"), GENERATION).unwrap();
        if lose {
            let mut pattern = vec![false; before];
            pattern.push(true);
            store.lose_confirmations(&pattern);
        }
        engine.start_writer_with(store).unwrap();
        let engine = Arc::new(engine);
        let (sender, delivered) = mpsc::channel();
        let database = fx.scratch.path.join("app.db");
        let successor: crate::generated::registration::Successor = Box::new(move |registration| {
            Box::new(Delivered {
                registration: Some(registration),
                database,
                sender,
            })
        });
        catalogue(&fx, &specification);
        let catalogued: Vec<i64> = artifacts(&fx).iter().map(|row| row.0).collect();
        let recorded = |fx: &Staging7| -> Vec<(u32, String, i64)> {
            let conn = connection(fx);
            let mut statement = conn
                .prepare("SELECT ordinal, role, entity_id FROM native_registration_identities ORDER BY ordinal, role")
                .unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let id = submit_owning(&engine, &fx, &codec, 1, &specification, publishing(registering(successor)));
        let (settlement, identities) = delivered.recv_timeout(WAIT).unwrap();
        wait_for(&engine, id, JobState::Succeeded);
        assert!(
            matches!(&settlement, Settlement::Committed { replayed, .. } if *replayed == lose),
            "lost {lose}: {settlement:?}"
        );
        let Some(Some(Captured::Recorded(identities))) = identities else {
            panic!("lost {lose}: {identities:?}");
        };
        let delivered: Vec<(u32, String, i64)> =
            identities.iter().map(|identity| (identity.ordinal, identity.role.name().to_owned(), identity.id)).collect();
        assert_eq!(delivered, recorded(&fx), "lost {lose}");
        assert_eq!(delivered.len(), 2);
        // The replaced archive keeps its catalogued row's id; the new one is
        // new. Neither is read again from the catalogue, which has changed.
        assert!(delivered.iter().all(|(_, role, _)| role == "artifact"));
        assert!(delivered.iter().any(|(_, _, id)| catalogued.contains(id)));
        assert_eq!(artifacts(&fx).len(), 1, "the catalogue changed after registration");
        assert!(engine.join().settled());
    }
}

/// §8 A, E2-R1 F8: the private directory could not be held again after the
/// replacement was issued, so the registration-ready state holds no
/// directory. The registration needs none: its authority is the records', and
/// the round commits all the same.
#[test]
fn a_ready_state_without_its_directory_is_registered_from_the_records() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let path = "held/refused.7z";
    fx.write(path, b"the archive CreatorCrate published");
    let mut plan = two_plans()[1].clone();
    plan["path"] = json!(path);
    plan["incumbent"] = super::super::incumbent(&fx, path);
    let specification = create_specification(json!([plan]));
    let _refused = RefusedHold::of(path);
    let engine = staging_engine(&fx, 2);
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert!(!received.directory, "the directory was not held again");
    assert!(received.owned);
    assert_eq!(received.outputs, [OutputState::Replaced]);
    assert_eq!(
        received.settlement,
        Settlement::Committed {
            reply: crate::persistence::generated::committed_reply(1, 1),
            replayed: false
        }
    );
    let sevenz = container(&members[1]);
    assert_eq!(read(&fx, path).unwrap(), sevenz);
    assert!(artifacts(&fx).iter().any(|row| row.1 == path && row.2 == sha256(&sevenz)));
    assert_eq!(receipts(&fx).len(), 1);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    assert!(engine.join().settled());
}

/// Begins refusing to hold the private directory again after a call on
/// `path`, until dropped.
struct RefusedHold(String);

impl RefusedHold {
    fn of(path: &str) -> RefusedHold {
        crate::durable::resumable::REFUSED_HOLDS.lock().unwrap().push(path.to_owned());
        RefusedHold(path.to_owned())
    }
}

impl Drop for RefusedHold {
    fn drop(&mut self) {
        crate::durable::resumable::REFUSED_HOLDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|path| *path != self.0);
    }
}

/// §8 C: with nothing to register the result is passed on as it is, with no
/// write, no receipt and no business row: nothing staged (`Unbegun`, the
/// record still `preparing`), and a completion that fixed no round because
/// the session's retirement refused the only admitted call.
#[test]
fn without_a_round_nothing_is_registered_and_the_result_is_passed_on() {
    // Unbegun: one plan's rendering fails, the other's destination is not
    // authorized.
    let fx = Staging7::new();
    let _ = sources(&fx);
    fx.write("set_webp_q90.7z", b"not authorized");
    let codec = fx.codec("echo 'decoder exploded' >&2; exit 3", "cat", "");
    let engine = staging_engine(&fx, 2);
    let (id, received) = registered(&engine, &fx, &codec, 1, &create_specification(two_plans()), None);
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!((received.settlement, received.physical), (Settlement::NotRequired, Physical::Unbegun));
    assert!(received.owned && received.directory);
    assert_eq!(received.outputs, [OutputState::NotPublished, OutputState::NotPublished]);
    assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
    assert!(receipts(&fx).is_empty() && artifacts(&fx).is_empty());
    assert!(engine.join().settled());

    // No round: the retirement refused the admitted call's permit.
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (reached_tx, reached) = mpsc::channel();
    let (proceed, proceed_rx) = mpsc::channel::<()>();
    let probe = observing(move |point, _, _| {
        if point == Point::Admitted(0) {
            reached_tx.send(()).unwrap();
            proceed_rx.recv_timeout(WAIT).unwrap();
        }
        Action::Continue
    });
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, Some(probe));
    reached.recv_timeout(WAIT).unwrap();
    let catalogued = artifacts(&fx);
    engine.shutdown_within(Duration::from_secs(30));
    proceed.send(()).unwrap();
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Cancelled);
    assert_eq!(
        (received.settlement, received.physical),
        (
            Settlement::NotRequired,
            Physical::Finished {
                registration: None,
                after_registration: Phase::Cleanup
            }
        )
    );
    assert!(receipts(&fx).is_empty());
    assert_eq!(artifacts(&fx), catalogued);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    assert!(engine.join().complete());
}

/// §8 D, §20: a stop requested once the physical execution completed, by a
/// cancellation of the running job or by the session's retirement, neither
/// withholds nor ends the registration of the applied effects: the round
/// commits (during the retirement's drain, as settlement) and the result
/// reaches the successor as committed. The job itself settles `cancelled`:
/// declaring the job's work complete is the final consumer's (E2D), not the
/// registration's.
#[test]
fn a_stop_after_the_physical_completion_does_not_withhold_the_registration() {
    for retire in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = staging_engine(&fx, 2);
        let (reached_tx, reached) = mpsc::channel();
        let (proceed, proceed_rx) = mpsc::channel::<()>();
        let probe = observing(move |point, _, _| {
            if point == Point::Finished {
                reached_tx.send(()).unwrap();
                proceed_rx.recv_timeout(WAIT).unwrap();
            }
            Action::Continue
        });
        let (id, received) = registered(&engine, &fx, &codec, 1, &specification, Some(probe));
        reached.recv_timeout(WAIT).unwrap();
        if retire {
            engine.shutdown_within(Duration::from_secs(30));
        } else {
            engine.cancel(id).unwrap();
        }
        proceed.send(()).unwrap();
        let received = received.recv_timeout(WAIT).unwrap();
        wait_for(&engine, id, JobState::Cancelled);
        assert!(received.stopped, "retire: {retire}");
        assert!(
            matches!(received.settlement, Settlement::Committed { replayed: false, .. }),
            "retire: {retire}: {:?}",
            received.settlement
        );
        assert_eq!(receipts(&fx).len(), 1, "retire: {retire}");
        assert_eq!(fx.operations(), [("cleanup".to_owned(), None)], "retire: {retire}");
        assert_eq!(artifacts(&fx).len(), 2, "retire: {retire}");
        if retire {
            assert!(engine.join().complete());
        } else {
            assert!(engine.join().settled());
        }
    }
}

/// §22 A to J: with the only execution worker free, another connection holds
/// the database's write lock when the round is handed over. The registration
/// waits for the write owner without a worker: unrelated work takes the
/// worker and keeps it, the published files stay as they are and nothing is
/// registered meanwhile. Once the lock is released the write owner's next
/// attempt commits the round exactly once, with no browser, recovery check or
/// new admission, while the unrelated work still holds the worker; nothing
/// physical is issued again, and the request unit comes back with the result.
#[test]
fn a_registration_waits_out_real_contention_without_a_worker_and_commits_once() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let lock: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::default();
    let (held, holding) = (Arc::clone(&lock), fx.scratch.path.join("app.db"));
    let issued = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&issued);
    let probe = observing(move |point, _, _| {
        if matches!(point, Point::Issued(_)) {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        if point == Point::Finished {
            let holder = rusqlite::Connection::open(&holding).unwrap();
            holder.execute_batch("BEGIN IMMEDIATE").unwrap();
            *held.lock().unwrap() = Some(holder);
        }
        Action::Continue
    });
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, Some(probe));
    eventually("the registration never waited", || {
        matches!(engine.status(id).unwrap().write, Some(WriteView::Deferred { reason: "contention", uncertain: false, reopening: false }))
    });
    let published = files(&fx.project());
    let (release, released) = mpsc::channel::<()>();
    let other = engine
        .submit(
            2,
            "other",
            Work::Test(Box::new(move |_| {
                let _ = released.recv_timeout(WAIT);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    wait_for(&engine, other, JobState::Running);
    assert!(receipts(&fx).is_empty(), "nothing registered while the lock is held");
    assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
    drop(lock.lock().unwrap().take());
    eventually("the round was never registered", || receipts(&fx).len() == 1);
    assert_eq!(engine.status(other).unwrap().state, JobState::Running, "registered while the worker was busy");
    release.send(()).unwrap();
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert!(matches!(received.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", received.settlement);
    assert_eq!(received.request, Need::count(1));
    assert!(engine.writer_stats().unwrap().deferred >= 1);
    assert_eq!(issued.load(Ordering::SeqCst), 2);
    assert_eq!(files(&fx.project()), published, "nothing physical again");
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    assert!(engine.join().settled());
}

/// How many of the write owner's attempts precede the registration's own
/// in the staging of [`plans_with_incumbent`]: the registration is the
/// `writes_before_registration() + 1`th.
fn writes_before_registration() -> usize {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let stats = engine.writer_stats().unwrap();
    assert_eq!(stats.attempts, stats.committed);
    assert!(engine.join().settled());
    stats.committed as usize - 1
}

/// §22, §13 E: the registration's commit is applied but its confirmation is
/// lost. The write owner holds the request again, reopens its store, and its
/// next attempt recognizes the committed round from the receipt: committed
/// once, replayed. When that next attempt instead fails for a reason that
/// persists, the receipt is read once more before anything is handed on and
/// establishes the committed registration. When that reading fails too, the
/// result stays uncertain, never unapplied or refused, while the receipt the
/// first attempt committed stands; the existing recovery then settles the
/// operation from that receipt without registering again.
#[test]
fn a_lost_confirmation_is_replayed_and_a_later_failure_is_reconciled_or_stays_uncertain() {
    let before = writes_before_registration();
    // From which of the registration's own attempts on they fail.
    for failing in [None, Some(2..3), Some(2..usize::MAX)] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = Engine::new(staging_limits(2)).unwrap();
        let mut store = Store::open_writer(&fx.scratch.path.join("app.db"), GENERATION).unwrap();
        let mut pattern = vec![false; before];
        pattern.push(true);
        store.lose_confirmations(&pattern);
        engine.start_writer_with(store).unwrap();
        let engine = Arc::new(engine);
        let (sender, received) = mpsc::channel();
        let registrar = match failing.clone() {
            Some(failing) => Register::injecting(boundary(sender), Box::new(move |attempt| failing.contains(&attempt).then(persistent))),
            None => registering(boundary(sender)),
        };
        let (probe, issued) = counting();
        let id = submit(&engine, &fx, &codec, 1, &specification, registrar, Some(probe));
        let received = received.recv_timeout(WAIT).unwrap();
        wait_for(&engine, id, JobState::Succeeded);
        let stats = engine.writer_stats().unwrap();
        assert!(stats.reopens >= 1 && stats.deferred >= 1, "{stats:?}");
        assert_eq!(issued.load(Ordering::SeqCst), 2);
        let request = round(&received).clone();
        assert_eq!(receipts(&fx), [(received.operation.clone(), 1, request.permit_token.clone())]);
        assert_eq!(artifacts(&fx).len(), 2, "registered once");
        assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
        if failing != Some(2..usize::MAX) {
            assert!(
                matches!(received.settlement, Settlement::Committed { replayed: true, .. }),
                "{failing:?}: {:?}",
                received.settlement
            );
            assert!(engine.join().settled());
            continue;
        }
        let Settlement::Uncertain {
            failure: Some(Failure::Persistent),
            ..
        } = &received.settlement
        else {
            panic!("an uncertain commit stays uncertain: {:?}", received.settlement);
        };
        let registered = artifacts(&fx);
        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert_eq!(artifacts(&fx), registered, "settled from the receipt, nothing registered again");
        assert_eq!(receipts(&fx).len(), 1);
        assert!(engine.join().settled());
    }
}

/// §16, §13 F: one operation's registration fails for a reason that
/// persists. Its result says so, operation-local, never refused; its round
/// stays `registering` with every member protected and its published file in
/// place, and nothing is restored or disposed of. The write owner goes on:
/// another operation of the project is registered next. The existing
/// recovery later registers the first round through the same shared
/// transaction, once.
#[test]
fn a_persistent_failure_is_its_operations_alone_and_its_round_stays_due() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 2);
    let first = create_specification(json!([two_plans()[0].clone()]));
    let mut other = two_plans()[0].clone();
    other["path"] = json!("out/other.cbz");
    let second = create_specification(json!([other]));

    let (sender, received) = mpsc::channel();
    let failing = Register::injecting(boundary(sender), Box::new(|_| Some(persistent())));
    let id = submit(&engine, &fx, &codec, 1, &first, failing, None);
    let failed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let Settlement::Persistent {
        failure: Some(Failure::Persistent),
        shared: false,
        detail,
    } = &failed.settlement
    else {
        panic!("{:?}", failed.settlement);
    };
    assert!(detail.contains("injected persistent failure"), "{detail}");

    let (id, received) = registered(&engine, &fx, &codec, 2, &second, None);
    let committed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert!(matches!(committed.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", committed.settlement);

    let cbz = container(&members[0]);
    assert_eq!(receipts(&fx).len(), 1);
    assert_eq!(
        fx.operations(),
        [("registering".to_owned(), None), ("cleanup".to_owned(), None)]
    );
    assert_eq!(states(&fx, &failed.operation), [(Effect::Publish, ItemState::Applied, true)]);
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), cbz);
    assert_eq!(artifacts(&fx).iter().map(|row| row.1.as_str()).collect::<Vec<_>>(), ["out/other.cbz"]);

    let check = recovery_check(&fx, &engine, 3);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(
        fx.operations(),
        [
            ("settled".to_owned(), Some("resolved".to_owned())),
            ("settled".to_owned(), Some("resolved".to_owned()))
        ]
    );
    assert_eq!(receipts(&fx).len(), 2);
    let registered = artifacts(&fx);
    assert_eq!(registered.len(), 2);
    assert!(registered.iter().any(|row| row.1 == "out/set_jpg_q80.cbz" && row.2 == sha256(&cbz)));
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), cbz);
    assert!(engine.join().settled());
}

/// §13 B, §24: the catalogue row the replacement was authorized against
/// changes after the physical completion. The write owner's transaction
/// refuses the round as a business decision: nothing of either archive is
/// registered, no receipt, the round waits in `attention`. The refusal is
/// handed on as authoritative; no physical effect is reversed, every member
/// stays protected and the captured incumbent is kept.
#[test]
fn a_business_refusal_is_authoritative_and_changes_nothing_physical() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let database = fx.scratch.path.join("app.db");
    let probe = observing(move |point, _, _| {
        if point == Point::Finished {
            rusqlite::Connection::open(&database)
                .unwrap()
                .execute("UPDATE generated_artifacts SET sha256 = ?1 WHERE relative_path = 'set_webp_q90.7z'", ["c".repeat(64)])
                .unwrap();
        }
        Action::Continue
    });
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, Some(probe));
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let Settlement::Refused { reason, replayed: false } = &received.settlement else {
        panic!("{:?}", received.settlement);
    };
    assert!(reason.contains("did not match its admitted authorization"), "{reason}");
    assert!(receipts(&fx).is_empty());
    // REG-02: the refusal is recorded under the round and permit, with the
    // reason handed on.
    let request = round(&received).clone();
    assert_eq!(
        refusals(&fx),
        [(received.operation.clone(), 1, request.permit_token.clone(), reason.clone())]
    );
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert_eq!(artifacts(&fx).len(), 1, "nothing of the round registered");
    assert_eq!(
        states(&fx, &received.operation),
        [
            (Effect::Publish, ItemState::Applied, true),
            (Effect::Capture, ItemState::Applied, true),
            (Effect::Replace, ItemState::Applied, true),
        ]
    );
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    let slot = items(&fx, &received.operation)[1].retained_slot.clone().unwrap();
    let slot_path = fx.scratch.path.join("native").join(format!("op-{}", received.operation)).join(&slot);
    assert!(slot_path.join("set_webp_q90.7z").exists());
    assert!(engine.join().settled());
}

/// REG-02, E2C2-R1 F1: the refusing transaction commits but its
/// confirmation is lost. The write owner's next attempt reads the round's
/// recorded refusal and hands it on as refused, with the reason the refusing
/// transaction recorded; when that next attempt fails for a reason that
/// persists, the reconciliation reads the same record. The refusal is
/// recorded once, nothing of the round is registered, and nothing is
/// inferred from the `attention` phase.
#[test]
fn a_refusal_whose_confirmation_is_lost_is_recognized_from_its_record() {
    let before = writes_before_registration();
    for failing in [None, Some(2..3)] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = Engine::new(staging_limits(2)).unwrap();
        let mut store = Store::open_writer(&fx.scratch.path.join("app.db"), GENERATION).unwrap();
        let mut pattern = vec![false; before];
        pattern.push(true);
        store.lose_confirmations(&pattern);
        engine.start_writer_with(store).unwrap();
        let engine = Arc::new(engine);
        let (sender, received) = mpsc::channel();
        let registrar = match failing.clone() {
            Some(failing) => Register::injecting(boundary(sender), Box::new(move |attempt| failing.contains(&attempt).then(persistent))),
            None => registering(boundary(sender)),
        };
        let database = fx.scratch.path.join("app.db");
        let probe = observing(move |point, _, _| {
            if point == Point::Finished {
                rusqlite::Connection::open(&database)
                    .unwrap()
                    .execute("UPDATE generated_artifacts SET sha256 = ?1 WHERE relative_path = 'set_webp_q90.7z'", ["c".repeat(64)])
                    .unwrap();
            }
            Action::Continue
        });
        let id = submit(&engine, &fx, &codec, 1, &specification, registrar, Some(probe));
        let received = received.recv_timeout(WAIT).unwrap();
        wait_for(&engine, id, JobState::Succeeded);
        let stats = engine.writer_stats().unwrap();
        assert!(stats.reopens >= 1 && stats.deferred >= 1, "{failing:?}: {stats:?}");
        let Settlement::Refused { reason, replayed: true } = &received.settlement else {
            panic!("{failing:?}: {:?}", received.settlement);
        };
        assert!(reason.contains("did not match its admitted authorization"), "{reason}");
        let request = round(&received).clone();
        assert_eq!(
            refusals(&fx),
            [(received.operation.clone(), 1, request.permit_token.clone(), reason.clone())],
            "{failing:?}"
        );
        assert!(receipts(&fx).is_empty());
        assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
        assert_eq!(artifacts(&fx).len(), 1, "nothing of the round registered");
        assert!(engine.join().settled());
    }
}

/// A read of one entry of project 7's directory, held by [`Reading`]; the
/// category deletion tests hold it against a deletion's vacating claim.
pub(crate) struct Read {
    pub(crate) path: &'static str,
    pub(crate) names: crate::durable::Names,
    pub(crate) released: std::sync::atomic::AtomicBool,
}

impl crate::jobs::Footprint for Read {
    fn binding(&self) -> crate::jobs::Binding<'_> {
        crate::jobs::Binding {
            project: "7",
            root: "projects",
            directory: "7-p",
            names: self.names,
        }
    }

    fn reads(&self, path: &str, beneath: bool, names: crate::durable::Names) -> bool {
        let fold = |name: &str| match names {
            crate::durable::Names::Exact => name.to_owned(),
            _ => name.to_lowercase(),
        };
        let (held, path) = (fold(self.path), fold(path));
        !self.released.load(Ordering::Acquire)
            && (held == path || (beneath && held.strip_prefix(&path).is_some_and(|rest| rest.starts_with('/'))))
    }

    fn writes(&self, _: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        false
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &crate::jobs::Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &crate::jobs::Engaged) {
        self.released.store(true, Ordering::Release);
    }

    fn grant_reads(&self, _: &crate::jobs::Engaged) {
        self.released.store(false, Ordering::Release);
    }
}

/// A phased job of project 7 holding [`Read`] with one outcome unit until
/// `release` ends; it reports once it holds them.
pub(crate) struct Reading {
    pub(crate) footprint: Arc<Read>,
    pub(crate) held: Sender<()>,
    pub(crate) release: Receiver<()>,
}

impl Continuation for Reading {
    fn kind(&self) -> &'static str {
        "test_reader"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn phased(&self) -> bool {
        true
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => {
                drop(specification);
                let footprint: Arc<dyn crate::jobs::Footprint> = self.footprint.clone();
                Next::Await(
                    self,
                    crate::jobs::Wait::Authorize {
                        needs: vec![(Resource::Outcomes, Need::count(1))],
                        footprint,
                    },
                )
            }
            Completion::Reserved(reservation) => {
                self.held.send(()).unwrap();
                let _ = self.release.recv_timeout(WAIT);
                drop(reservation);
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("the reader resumed with {other:?}"))),
        }
    }
}

/// EA-11 / F4: an output whose destination another job's held read
/// excludes is deferred, never refused or failed: its claim is refused
/// typed, the output passed over holding nothing, an unrelated output of the
/// same operation is published meanwhile, and the operation waits for the
/// claim without a worker; once the read is released the deferred output
/// is admitted and published, and the round registers both, once.
#[test]
fn an_output_whose_destination_is_read_is_deferred_and_published_once_the_read_ends() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 3);
    let (held_tx, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let reader = Reading {
        footprint: Arc::new(Read {
            path: "out/set_jpg_q80.cbz",
            names: fx.composition.names(),
            released: std::sync::atomic::AtomicBool::new(false),
        }),
        held: held_tx,
        release: released,
    };
    let reading = engine.submit_gated(1, "7", Work::Continuation(Box::new(reader))).unwrap().id;
    let token = waiting_token(&engine, reading);
    engine
        .proceed(reading, &token, Some(Declared { bytes: 2, paths: 1 }), 0, b"{}", true)
        .unwrap();
    held.recv_timeout(WAIT).unwrap();

    let (probe, issued) = counting();
    let (id, received) = registered(&engine, &fx, &codec, 2, &specification, Some(probe));
    eventually("the deferred output never waited for its claim", || engine.authority_waiters() == (1, 0));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]), "the unrelated output went on");
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz"), None, "nothing written beside the read");
    assert_eq!(issued.load(Ordering::SeqCst), 1);
    assert!(received.try_recv().is_err());
    assert!(receipts(&fx).is_empty());
    assert!(matches!(engine.status(id).unwrap().state, JobState::Running));

    release.send(()).unwrap();
    wait_for(&engine, reading, JobState::Succeeded);
    let received = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert!(matches!(received.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", received.settlement);
    assert_eq!(received.outputs, [OutputState::Published, OutputState::Replaced]);
    assert_eq!(issued.load(Ordering::SeqCst), 2, "each archive's call was issued once");
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!(receipts(&fx).len(), 1);
    assert_eq!(engine.authority_waiters(), (0, 0));
    assert!(engine.join().settled());
}

mod cleanup;
mod recovered;
