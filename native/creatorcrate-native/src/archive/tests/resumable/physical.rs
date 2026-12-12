//! The shared physical execution of generated outputs
//! (`crate::generated::resumable`) receiving the actual owned result of the
//! resumable Archive staging on the permanent engine: real staged archives,
//! real SQLite through the session's write owner, real publication and
//! replacement in the project directory, and the existing recovery job
//! interpreting the durable state it leaves. Its successor here is a test
//! boundary that reports the registration-ready state and gives the
//! operation up, as an isolated verification ends; nothing registers.

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::allocations;
use crate::archive::resumable::publishing;
use crate::durable::resumable::Operation;
use crate::generated::resumable::{Action, Physical, Point, Probe, Ready, Registrar};
use crate::jobs::WriteView;
use crate::persistence::records::{ItemRecord, ItemState};

/// What the registration-ready boundary received.
#[derive(Debug)]
struct Boundary {
    kind: &'static str,
    physical: Physical,
    outputs: Vec<(String, OutputState, Option<FsErrorKind>)>,
    operation: String,
    /// Whether the job still owned the operation, and held its directory.
    owned: bool,
    directory: bool,
    request: Need,
    retained: Need,
    outcomes_in_use: Need,
    specifications_in_use: Need,
    structures_in_use: Need,
    /// What the execution structure handed over held.
    structure: Need,
}

/// The test's registration-ready boundary: it reports what it received and
/// gives the operation, its ownership and every reservation up.
struct Closing {
    ready: Option<Ready>,
    ledger: Arc<Ledger>,
    sender: Sender<Boundary>,
}

impl Continuation for Closing {
    fn kind(&self) -> &'static str {
        "archive_ready"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        // Stands in for the registration and cleanup chain, which installs
        // an owned job's result: this boundary gives that authority up.
        execution.forgo_result();
        if !matches!(completion, Completion::Resumed) {
            return Next::Done(Err(format!("the boundary resumed with {completion:?}")));
        }
        let Some(ready) = self.ready.take() else {
            return Next::Done(Err("nothing was handed over".to_owned()));
        };
        let operation = ready.operation.id().as_str().to_owned();
        let boundary = Boundary {
            kind: ready.kind.operation,
            physical: ready.physical,
            outputs: ready
                .outputs
                .iter()
                .map(|output| (output.path.clone(), output.state, output.reason))
                .collect(),
            owned: ready.operation.owns(ready.operation.generation(), &operation),
            directory: ready.operation.area().is_some(),
            operation,
            request: ready.request.holds(Resource::DatabaseRequests),
            retained: ready.retained.holds(Resource::Outcomes),
            outcomes_in_use: self.ledger.in_use(Resource::Outcomes),
            specifications_in_use: self.ledger.in_use(Resource::Specifications),
            structures_in_use: self.ledger.in_use(Resource::Structures),
            structure: ready.structure.holds(Resource::Structures),
        };
        drop(ready.operation.close());
        drop((ready.request, ready.retained));
        self.sender.send(boundary).unwrap();
        Next::Done(Ok(()))
    }
}

fn closing(ledger: &Arc<Ledger>, sender: Sender<Boundary>) -> Registrar {
    let ledger = Arc::clone(ledger);
    Box::new(move |ready| {
        Box::new(Closing {
            ready: Some(ready),
            ledger,
            sender,
        })
    })
}

/// The staging's successor: the shared physical execution of its result,
/// observed by `probe` if given.
fn executing(registrar: Registrar, probe: Option<Probe>) -> Successor {
    let Some(probe) = probe else {
        return publishing(registrar);
    };
    Box::new(move |staged: Staged| Box::new(staged.publication(registrar).probed(probe)))
}

fn observing(at: impl FnMut(Point, &Execution<'_>, &Operation) -> Action + Send + 'static) -> Probe {
    Probe {
        at: Box::new(at),
        decide: None,
    }
}

/// A probe that reports reaching `at` and waits there for `proceed`.
fn pausing(at: Point) -> (Probe, Receiver<()>, Sender<()>) {
    let (reached_tx, reached) = mpsc::channel();
    let (proceed, proceed_rx) = mpsc::channel::<()>();
    let probe = observing(move |point, _, _| {
        if point == at {
            reached_tx.send(()).unwrap();
            proceed_rx.recv_timeout(WAIT).unwrap();
        }
        Action::Continue
    });
    (probe, reached, proceed)
}

/// Stages `specification` (its catalogue expectations recorded first) and
/// executes what it staged, reporting at the boundary.
fn run(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    probe: Option<Probe>,
) -> (u64, Receiver<Boundary>) {
    catalogue(fx, specification);
    let (boundary_tx, boundary) = mpsc::channel();
    let successor = executing(closing(engine.resources(), boundary_tx), probe);
    let id = submit_resumable(engine, fx, codec, submission, specification, successor);
    (id, boundary)
}

/// [`run`], the job admitted bearing an owned result, as a live generated
/// composition admits it.
fn run_owned(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    probe: Option<Probe>,
) -> (u64, Receiver<Boundary>) {
    catalogue(fx, specification);
    let (boundary_tx, boundary) = mpsc::channel();
    let successor = executing(closing(engine.resources(), boundary_tx), probe);
    let id = submit_owning(engine, fx, codec, submission, specification, successor);
    (id, boundary)
}

/// The interrupted generated result `reader` holds.
fn interrupted(reader: &crate::jobs::ResultReader) -> &crate::generated::CreateOutcome {
    match crate::generated::result::view(reader) {
        Some(crate::generated::result::Generated::Interrupted(outcome)) => outcome,
        _ => panic!("the job's owned result is not an interrupted generated result"),
    }
}

fn items(fx: &Staging7) -> Vec<ItemRecord> {
    fx.store().items(&fx.operation()).unwrap()
}

/// `(effect, state, pending)` of every item, in order.
fn states(fx: &Staging7) -> Vec<(Effect, ItemState, bool)> {
    items(fx).iter().map(|item| (item.effect, item.state, item.pending)).collect()
}

fn read(fx: &Staging7, path: &str) -> Option<Vec<u8>> {
    std::fs::read(fx.project().join(path)).ok()
}

/// Every catalogue row of a generated artifact: what a registration would
/// change.
fn artifacts(fx: &Staging7) -> Vec<(i64, String, String, i64)> {
    let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
    let mut statement = conn
        .prepare("SELECT id, relative_path, sha256, size_bytes FROM generated_artifacts ORDER BY id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// `(state, pending)` of the first item, read on a plain connection that
/// writes nothing, so it answers while another connection holds the
/// database's write lock.
fn first_item(fx: &Staging7) -> (String, bool) {
    rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .query_row(
            "SELECT state, pending FROM native_operation_items WHERE ordinal = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// The job's terminal state, once it settled.
fn terminal(engine: &Engine, id: u64) -> JobState {
    let deadline = Instant::now() + WAIT;
    loop {
        let state = engine.status(id).unwrap().state;
        if !matches!(state, JobState::Queued | JobState::Running) {
            return state;
        }
        assert!(Instant::now() < deadline, "job {id} never settled");
        thread::sleep(Duration::from_millis(2));
    }
}

/// The single plan of [`two_plans`] replacing the archive the application
/// recorded at `path`, which holds `incumbent`.
fn replacing(fx: &Staging7, path: &str, incumbent: &[u8]) -> Value {
    fx.write(path, incumbent);
    let mut plan = two_plans()[1].clone();
    plan["path"] = json!(path);
    plan["incumbent"] = super::super::incumbent(fx, path);
    plan
}

fn retained(items: usize) -> Need {
    Need::new(items, items as u64 * crate::durable::RECORDED_ITEM_BYTES)
}

/// §29, A, B, J: the actual staging result reaches the shared execution as
/// owned values. Its intent is recorded once, each archive admitted with its
/// catalogue authorization immediately before its call and issued under its
/// permit; the CBZ is published under a directory created only then, and
/// the 7z replaces the archive the application recorded, captured into a
/// slot of the operation's directory. Both outcomes are recorded through the
/// write owner and the completion commits, fixing the first registration
/// round: the registration-ready state is handed over with the operation
/// still owned, its round, one outcome kept for the retained incumbent, the
/// specification released. Nothing is registered, restored or disposed of
/// by the execution; the existing recovery, once the operation is given up,
/// takes the state for a registration due and settles it from the records
/// alone, issuing no physical effect again.
#[test]
fn the_staged_archives_are_published_and_replaced_up_to_the_registration_ready_boundary() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let engine = staging_engine(&fx, 2);
    let issued = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&issued);
    let probe = observing(move |point, _, _| {
        if matches!(point, Point::Issued(_)) {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        Action::Continue
    });
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert_eq!(catalogued.len(), 1, "the incumbent's artifact");
    assert_eq!(boundary.kind, "archive_create");
    assert_eq!(fx.calls(), two_plan_calls(&members), "the staging's codec runs, once each");
    assert_eq!(issued.load(Ordering::SeqCst), 2, "each archive's call was issued once");
    let Physical::Finished {
        registration: Some(registration),
        after_registration,
    } = &boundary.physical
    else {
        panic!("{boundary:?}");
    };
    assert_eq!((registration.round, registration.operation_id.as_str()), (1, boundary.operation.as_str()));
    assert_eq!(*after_registration, Phase::Cleanup);
    assert_eq!(
        boundary.outputs,
        [
            ("out/set_jpg_q80.cbz".to_owned(), OutputState::Published, None),
            ("set_webp_q90.7z".to_owned(), OutputState::Replaced, None),
        ]
    );
    assert!(boundary.owned && boundary.directory);
    assert_eq!(boundary.request, Need::count(1));
    assert_eq!(boundary.retained, retained(1));
    assert_eq!(boundary.outcomes_in_use, boundary.retained);
    // The execution structure of the two outputs and their successors, of
    // its own resource, moves on. The specification is the storage of the
    // job's claims (EA-02-WP2-C1): its one unit and exactly its measured
    // bytes stay held while the claims protect the registration, any
    // restoration and the cleanup, until the job's last step has returned.
    assert!(boundary.structure.bytes > 0, "{:?}", boundary.structure);
    assert_eq!(boundary.structures_in_use, boundary.structure);
    assert_eq!(boundary.specifications_in_use.count, 1, "{:?}", boundary.specifications_in_use);
    assert!(boundary.specifications_in_use.bytes > 0);

    // The published bytes are the staged bytes, and the records hold their
    // digest and length.
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    let items = items(&fx);
    for (item, members) in [(&items[0], &members[0]), (&items[2], &members[1])] {
        let context: Value = serde_json::from_str(item.registration_context.as_deref().unwrap()).unwrap();
        let bytes = container(members);
        assert_eq!(context["sha256"], json!(sha256(&bytes)), "{}", item.path);
        assert_eq!(context["size_bytes"], json!(bytes.len()), "{}", item.path);
    }
    assert_eq!(
        states(&fx),
        [
            (Effect::Publish, ItemState::Applied, true),
            (Effect::Capture, ItemState::Applied, true),
            (Effect::Replace, ItemState::Applied, true),
        ]
    );
    assert_eq!(items[1].registration_context.as_deref(), Some(SUPERSEDED));
    let slot = items[1].retained_slot.clone().expect("the capture records its slot");
    let record = fx.store().operation(&fx.operation()).unwrap().unwrap();
    assert_eq!((record.phase, record.registration_round), (Phase::Registering, 1));
    assert_eq!(record.permit_token.as_deref(), Some(registration.permit_token.as_str()));
    // The captured incumbent is kept in its slot; both candidates are gone,
    // published; nothing is registered.
    assert_eq!(
        operation_entries(&fx, &boundary.operation),
        [".creatorcrate-operation".to_owned(), format!("{slot}/set_webp_q90.7z")]
    );
    let slot_path = fx.scratch.path.join("native").join(format!("op-{}", boundary.operation)).join(&slot);
    assert_eq!(std::fs::read(slot_path.join("set_webp_q90.7z")).unwrap(), b"the archive CreatorCrate published");
    assert_eq!(artifacts(&fx), catalogued, "nothing is registered");
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_nothing_reserved(&engine);

    // J: the existing recovery, given the operation, takes the boundary for
    // a registration due: it registers the round from the recorded facts
    // through the existing registration transaction, disposes of the
    // superseded incumbent only once that committed, repeats no physical
    // effect and settles the operation.
    let project = files(&fx.project());
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(files(&fx.project()), project, "nothing is published or replaced again");
    assert!(!slot_path.exists(), "disposed of once its replacement's registration committed");
    let registered = artifacts(&fx);
    let row = |path: &str| registered.iter().find(|row| row.1 == path).cloned();
    let (cbz, sevenz) = (container(&members[0]), container(&members[1]));
    assert_eq!(row("out/set_jpg_q80.cbz").map(|row| (row.2, row.3)), Some((sha256(&cbz), cbz.len() as i64)));
    assert_eq!(row("set_webp_q90.7z").map(|row| (row.0, row.2)), Some((catalogued[0].0, sha256(&sevenz))));
    assert!(fx.native().is_empty());
    assert!(engine.join().settled());
}

/// EA-02-WP2 E, G, H: two operations of one project planning the same free
/// destination both pass their execution boundary and stage, neither
/// holding the destination before its own publication. Whichever is
/// submitted first, the one held back before its admission
/// (`Point::Held`) finds the other's archive published there: its admission
/// leaves the two creations to the no-replace publication, which refuses
/// it as `Occupied`, the existing per-output outcome, and the other's bytes
/// stay. The held-back job keeps its project's exact authority through its
/// admission, issue and recording until it settles: a granted job of the
/// project waits for it, then runs.
#[test]
fn one_destination_planned_twice_is_decided_at_its_publication_in_either_order() {
    for held_first in [true, false] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = staging_engine(&fx, 3);
        let specification = create_specification(json!([two_plans()[0].clone()]));
        let (probe, reached, proceed) = pausing(Point::Held(0));
        let mut probe = Some(probe);
        let mut submitted = Vec::new();
        for (submission, held) in [(1, held_first), (2, !held_first)] {
            let (id, boundary) = run(&engine, &fx, &codec, submission, &specification, if held { probe.take() } else { None });
            submitted.push((held, id, boundary));
        }
        reached.recv_timeout(WAIT).unwrap();
        let (_, free_id, free_boundary) = submitted.iter().find(|(held, ..)| !held).unwrap();
        let won = free_boundary.recv_timeout(WAIT).unwrap();
        assert_eq!(won.outputs, [("out/set_jpg_q80.cbz".to_owned(), OutputState::Published, None)]);
        wait_for(&engine, *free_id, JobState::Succeeded);
        let (_, held_id, held_boundary) = submitted.iter().find(|(held, ..)| *held).unwrap();
        assert_eq!(engine.authority(*held_id), Some((false, Some(true))));
        let (started_tx, started) = mpsc::channel();
        let later = engine
            .submit(
                3,
                "7",
                Work::Test(Box::new(move |_| {
                    started_tx.send(()).unwrap();
                    Ok(())
                })),
            )
            .unwrap()
            .id;
        thread::sleep(Duration::from_millis(40));
        assert_eq!(engine.status(later).unwrap().state, JobState::Queued);
        proceed.send(()).unwrap();
        let lost = held_boundary.recv_timeout(WAIT).unwrap();
        assert_eq!(
            lost.outputs,
            [("out/set_jpg_q80.cbz".to_owned(), OutputState::NotPublished, Some(FsErrorKind::Occupied))]
        );
        wait_for(&engine, *held_id, JobState::Succeeded);
        started.recv_timeout(WAIT).unwrap();
        wait_for(&engine, later, JobState::Succeeded);
        assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

/// EA-02-WP2-R1 M1 at publication: a project the catalogue archives, or
/// gives another directory, after the staging and before an output's
/// admission is found in that admission's own transaction: the output is
/// refused `not_applied` as stale authorization with nothing attempted, and
/// nothing is published. Its destination's live claim is given up with the
/// refusal, and the job releases every claim when it ends.
#[test]
fn a_project_gone_stale_before_an_admission_publishes_nothing() {
    for change in ["UPDATE projects SET archived_at = datetime('now') WHERE id = 7", "UPDATE projects SET project_dir = '7-x' WHERE id = 7"] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = staging_engine(&fx, 3);
        let specification = create_specification(json!([two_plans()[0].clone()]));
        let (probe, reached, proceed) = pausing(Point::Held(0));
        let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
        reached.recv_timeout(WAIT).unwrap();
        assert_eq!(engine.authority(id), Some((false, Some(true))));
        rusqlite::Connection::open(fx.scratch.path.join("app.db"))
            .unwrap()
            .execute_batch(change)
            .unwrap();
        proceed.send(()).unwrap();
        let refused = boundary.recv_timeout(WAIT).unwrap();
        assert_eq!(
            refused.outputs,
            [("out/set_jpg_q80.cbz".to_owned(), OutputState::NotPublished, Some(FsErrorKind::NotAdmitted))],
            "{change}"
        );
        let items = items(&fx);
        assert!(
            items[0].detail.as_deref().is_some_and(|detail| detail.contains("stale authorization")),
            "{change}: {:?}",
            items[0].detail
        );
        assert!(read(&fx, "out/set_jpg_q80.cbz").is_none(), "{change}: published");
        wait_for(&engine, id, JobState::Succeeded);
        assert_eq!(engine.authority(id), Some((false, Some(false))));
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

/// D, E: an archive whose catalogue authorization no longer holds is
/// refused at its admission, recorded `not_applied` with nothing attempted
/// (its destination directory is not even created), and an incumbent that
/// no longer holds the recorded bytes is refused where its capture finds it,
/// kept as it is. Each refusal is its own output's; the completion fixes no
/// round, and the existing recovery settles the operation.
#[test]
fn a_refused_admission_and_a_changed_incumbent_publish_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    // After the specification was planned: another artifact recorded at the
    // free destination, and the incumbent rewritten.
    catalogue(&fx, &specification);
    rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
             VALUES (900, 7, 'out/set_jpg_q80.cbz', 'cbz', 'archives', 'standalone', 'x', 0)",
        )
        .unwrap();
    fx.write("set_webp_q90.7z", b"rewritten since it was planned");
    let engine = staging_engine(&fx, 2);
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, None);
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert_eq!(
        boundary.physical,
        Physical::Finished {
            registration: None,
            after_registration: Phase::Cleanup
        }
    );
    assert_eq!(
        boundary.outputs,
        [
            ("out/set_jpg_q80.cbz".to_owned(), OutputState::NotPublished, Some(FsErrorKind::NotAdmitted)),
            ("set_webp_q90.7z".to_owned(), OutputState::NotPublished, Some(FsErrorKind::Changed)),
        ]
    );
    // Nothing is retained, yet one outcome stays for the cleanup's
    // settlement (E2D-D2).
    assert_eq!(boundary.retained, retained(1));
    let items = items(&fx);
    assert!(
        items[0].detail.as_deref().is_some_and(|d| d.starts_with("not authorized: a generated artifact is now recorded")),
        "{:?}",
        items[0].detail
    );
    assert_eq!(
        states(&fx),
        [
            (Effect::Publish, ItemState::NotApplied, false),
            (Effect::Capture, ItemState::NotApplied, false),
            (Effect::Replace, ItemState::NotApplied, false),
        ]
    );
    assert!(!fx.project().join("out").exists(), "nothing of a refused admission is attempted");
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"rewritten since it was planned");
    assert_eq!(operation_entries(&fx, &boundary.operation), [".creatorcrate-operation"]);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);

    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(fx.native().is_empty());
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"rewritten since it was planned");
    assert!(engine.join().settled());
}

/// Records another artifact at the free destination after the
/// specification was planned, so that archive's admission is refused and its
/// result given a detail once its candidate is held.
fn refusing_free_admission(fx: &Staging7) {
    rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
             VALUES (900, 7, 'out/set_jpg_q80.cbz', 'cbz', 'archives', 'standalone', 'x', 0)",
        )
        .unwrap();
}

/// D3-1 R1-NBF-2: the independent check before any effect covers what the
/// representation can come to hold, not only what it holds: every staged
/// output's result can still be given a bounded detail (a refused admission,
/// here the CBZ's). A structural reservation holding exactly what the
/// representation holds when the execution begins (all the former check
/// required), or one byte less than the corrected bound, is refused before
/// the result's authority, the intent or any effect: nothing is recorded,
/// published, captured or replaced, the job's owned result is its terminal
/// state with every archive unattempted, and the existing recovery clears
/// the preparation. The producer's own sizing covers the corrected bound.
#[test]
fn a_structure_short_of_a_staged_outputs_future_detail_is_refused_before_any_effect() {
    let detail = crate::specification::allocation(crate::durable::MAX_DETAIL_BYTES as u64);
    for short in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        catalogue(&fx, &specification);
        refusing_free_admission(&fx);
        let before = files(&fx.project());
        let engine = staging_engine(&fx, 2);
        let (values_tx, values) = mpsc::channel();
        let (boundary_tx, boundary) = mpsc::channel();
        let registrar = closing(engine.resources(), boundary_tx);
        let successor: Successor = Box::new(move |staged: Staged| {
            Box::new(staged.publication(registrar).structured(move |reserved, held, required| {
                values_tx.send((reserved, held, required)).unwrap();
                if short { required - 1 } else { held }
            }))
        });
        let id = submit_owning(&engine, &fx, &codec, 1, &specification, successor);
        let (reserved, held, required) = values.recv_timeout(WAIT).unwrap();
        let state = terminal(&engine, id);
        println!("NBF-2 short={short}: reserved {reserved}, held {held}, required {required}; {state:?}");
        // Both archives were staged with no detail yet: each can still be
        // given one of at most MAX_DETAIL_BYTES, beside everything held.
        assert_eq!(required - held, 2 * detail, "reserved {reserved}, held {held}, required {required}");
        assert!(required <= reserved, "the producer's sizing covers it: {reserved} < {required}");
        let kept = if short { required - 1 } else { held };
        let JobState::Failed(why) = &state else {
            panic!("{state:?}");
        };
        assert!(
            why.starts_with(&format!("the structural reservation of {kept} bytes does not cover the {required}")),
            "{why}"
        );
        assert!(boundary.try_recv().is_err(), "nothing reached the registration-ready boundary");
        // No intent, no effect: the operation is still preparing with no
        // item, nothing public changed and the codec ran only to stage.
        assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
        assert!(items(&fx).is_empty());
        assert_eq!(files(&fx.project()), before);
        assert!(!fx.project().join("out").exists());
        assert_eq!(fx.calls(), two_plan_calls(&members));
        // The job's result is its terminal state alone: no accepted effect
        // is made up for it.
        let reader = owned_reader(&engine, id);
        let outcome = interrupted(&reader);
        assert_eq!(
            outcome.outputs.iter().map(|output| output.state).collect::<Vec<_>>(),
            [OutputState::NotAttempted, OutputState::NotAttempted]
        );
        assert!(outcome.outputs.iter().all(|output| output.detail.is_none()));
        assert!(outcome.failure.as_deref().is_some_and(|failure| failure.contains("does not cover")));
        drop(reader);
        acknowledge(&engine, id);
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_nothing_reserved(&engine);
        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
        assert!(engine.join().settled());
    }
}

/// C: the incumbent is captured, and the final stop decision before its
/// replacement's publication stops it. Both items keep their actual state:
/// the capture applied, its slot retained; the replacement not applied,
/// its candidate kept where its record locates it. The completion fixes no
/// round and moves the operation to `attention`; one outcome is kept for
/// the incumbent's settlement. The existing recovery restores the
/// incumbent and removes the candidate.
#[test]
fn a_captured_incumbent_whose_replacement_was_stopped_stays_captured_for_recovery() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[1]));
    let original = b"the archive CreatorCrate published".to_vec();
    let specification = create_specification(json!([replacing(&fx, "set_webp_q90.7z", &original)]));
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let engine = staging_engine(&fx, 2);
    // Stops once the capture has freed the destination: at the
    // replacement's publication.
    let destination = fx.project().join("set_webp_q90.7z");
    let probe = Probe {
        decide: Some(Box::new(move || if destination.exists() { Flow::Continue } else { Flow::Stop })),
        ..observing(|_, _, _| Action::Continue)
    };
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert_eq!(
        boundary.physical,
        Physical::Finished {
            registration: None,
            after_registration: Phase::Attention
        }
    );
    assert_eq!(boundary.outputs, [("set_webp_q90.7z".to_owned(), OutputState::Stopped, None)]);
    assert_eq!(boundary.retained, retained(1));
    assert_eq!(
        states(&fx),
        [(Effect::Capture, ItemState::Applied, true), (Effect::Replace, ItemState::NotApplied, true)]
    );
    let items = items(&fx);
    let (slot, stage) = (items[0].retained_slot.clone().unwrap(), items[1].stage_name.clone().unwrap());
    assert_eq!(items[1].detail.as_deref(), Some("stopped after the incumbent was captured"));
    assert_eq!(items[1].stage_length, Some(container(&members[1]).len() as u64));
    assert!(read(&fx, "set_webp_q90.7z").is_none(), "captured");
    let dir = fx.scratch.path.join("native").join(format!("op-{}", boundary.operation));
    assert_eq!(std::fs::read(dir.join(&slot).join("set_webp_q90.7z")).unwrap(), original);
    assert_eq!(std::fs::read(dir.join(&stage)).unwrap(), container(&members[1]));
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);

    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), original, "restored by recovery");
    assert_eq!(fx.operations()[0].0, "settled");
    assert!(fx.native().is_empty());
    assert_eq!(artifacts(&fx), catalogued, "nothing is registered");
    assert!(engine.join().settled());
}

/// H: a stop accepted after the first archive's admission, before its
/// permit: the call's own final stop decision settles it as stopped, with
/// nothing public, and the second archive is never attempted. Both are
/// recorded so, nothing is protected, and recovery settles the operation.
#[test]
fn a_stop_before_issue_leaves_every_archive_unapplied() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (probe, reached, proceed) = pausing(Point::Admitted(0));
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    reached.recv_timeout(WAIT).unwrap();
    // Admitted: pending, so protected, but not issued.
    assert_eq!(states(&fx)[0], (Effect::Publish, ItemState::Planned, true));
    engine.cancel(id).unwrap();
    proceed.send(()).unwrap();
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Cancelled);

    assert_eq!(
        boundary.physical,
        Physical::Finished {
            registration: None,
            after_registration: Phase::Cleanup
        }
    );
    assert_eq!(
        boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
        [OutputState::Stopped, OutputState::NotAttempted]
    );
    let items = items(&fx);
    assert_eq!(items[0].detail.as_deref(), Some("stopped before publication"));
    assert!(items[1..].iter().all(|item| item.detail.as_deref() == Some("not attempted")), "{items:?}");
    assert!(items.iter().all(|item| item.state == ItemState::NotApplied && !item.pending));
    assert!(!fx.project().join("out").exists());
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"the archive CreatorCrate published");
    assert_eq!(operation_entries(&fx, &boundary.operation), [".creatorcrate-operation"]);
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations()[0].0, "settled");
    assert!(engine.join().settled());
}

/// I: a stop accepted once the first archive was published, before its
/// outcome was recorded, overrides nothing: the outcome is recorded, the
/// completion fixes its registration round, and only the archive not yet
/// admitted is left unattempted, its staging removed. A partly completed
/// operation stays partly completed.
#[test]
fn a_stop_after_an_issued_effect_records_it_and_attempts_nothing_more() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (probe, reached, proceed) = pausing(Point::Issued(0));
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    reached.recv_timeout(WAIT).unwrap();
    engine.cancel(id).unwrap();
    proceed.send(()).unwrap();
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Cancelled);

    let Physical::Finished {
        registration: Some(_),
        after_registration: Phase::Cleanup,
    } = &boundary.physical
    else {
        panic!("{boundary:?}");
    };
    assert_eq!(
        boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
        [OutputState::Published, OutputState::NotAttempted]
    );
    assert_eq!(
        states(&fx),
        [
            (Effect::Publish, ItemState::Applied, true),
            (Effect::Capture, ItemState::NotApplied, false),
            (Effect::Replace, ItemState::NotApplied, false),
        ]
    );
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"the archive CreatorCrate published");
    assert_eq!(operation_entries(&fx, &boundary.operation), [".creatorcrate-operation"]);
    assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
    assert!(engine.join().settled());
}

/// §31, AR-01, WP1-R1 F2: with the only execution worker occupied by
/// unrelated work, a returned outcome is recorded by the independent write
/// owner once another connection's real write lock is released: it waits
/// out the contention holding no worker, needing no new admission and no
/// free worker, and the call is issued once.
#[test]
fn a_returned_outcome_waits_out_real_contention_and_is_recorded_while_every_worker_is_busy() {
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
        if point == Point::Issued(0) {
            let holder = rusqlite::Connection::open(&holding).unwrap();
            holder.execute_batch("BEGIN IMMEDIATE").unwrap();
            *held.lock().unwrap() = Some(holder);
        }
        Action::Continue
    });
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    let deadline = Instant::now() + WAIT;
    while !matches!(engine.status(id).unwrap().write, Some(WriteView::Deferred { .. })) {
        assert!(Instant::now() < deadline, "the recording never waited");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    // The only worker is free: unrelated work takes it and keeps it.
    let (release, released) = mpsc::channel::<()>();
    let other = engine
        .submit(2, "other", Work::Test(Box::new(move |_| {
            let _ = released.recv_timeout(WAIT);
            Ok(())
        })))
        .unwrap()
        .id;
    wait_for(&engine, other, JobState::Running);
    assert_eq!(first_item(&fx), ("planned".to_owned(), true), "not recorded while held");
    drop(lock.lock().unwrap().take());
    let deadline = Instant::now() + WAIT;
    while first_item(&fx) != ("applied".to_owned(), true) {
        assert!(Instant::now() < deadline, "the outcome was never recorded");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(engine.status(other).unwrap().state, JobState::Running, "recorded while the worker was busy");
    release.send(()).unwrap();
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(issued.load(Ordering::SeqCst), 2);
    assert_eq!(
        boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
        [OutputState::Published, OutputState::Replaced]
    );
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    assert!(engine.join().settled());
}

/// F: a commit whose confirmation was lost (here, the outcome committed by
/// another connection before the write owner's attempt) is recognized from
/// the records by the replay and confirmed, never recorded twice or issued
/// again. A contradicting record is refused instead, a failure attempting
/// again does not address (SET-01, E2C1-R1 F2, assignment §13 A, C and H):
/// the write owner hands the recording back at once and the job ends with
/// the typed unresolved result, which keeps the actual outcome (the CBZ
/// published, its item applied) beside the recording's settlement, never
/// presenting the publication as failed. Nothing further is issued, the
/// record stays as it is, its path protected, and the job's ownership ends
/// with it, so recovery in the same session acquires the operation and
/// settles it from the records alone, issuing, reversing and registering
/// nothing.
#[test]
fn a_lost_confirmation_is_replayed_and_a_contradiction_halts_without_repeating_anything() {
    for contradict in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = staging_engine(&fx, 2);
        let database = fx.scratch.path.join("app.db");
        let issued = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&issued);
        let ledger = Arc::clone(engine.resources());
        let before = Arc::new(std::sync::Mutex::new(None));
        let observed = Arc::clone(&before);
        let probe = observing(move |point, _, operation| {
            if matches!(point, Point::Issued(_)) {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            if point == Point::Issued(0) {
                // The execution's coverage once the call returned, before its
                // recording was submitted.
                *observed.lock().unwrap() =
                    Some((ledger.in_use(Resource::Structures), ledger.in_use(Resource::Outcomes)));
                if contradict {
                    rusqlite::Connection::open(&database)
                        .unwrap()
                        .execute(
                            "UPDATE native_operation_items SET state = 'uncertain', detail = 'another outcome' WHERE ordinal = 0",
                            [],
                        )
                        .unwrap();
                } else {
                    let mut store = Store::open_expecting(&database, GENERATION).unwrap();
                    store
                        .write(|w| {
                            crate::durable::record_outcomes(w, operation.id(), operation.next(), operation.issued().unwrap())
                        })
                        .unwrap();
                }
            }
            Action::Continue
        });
        let (id, boundary) = run_owned(&engine, &fx, &codec, 1, &specification, Some(probe));
        let reading;
        if contradict {
            let failed = terminal(&engine, id);
            assert!(
                matches!(&failed, JobState::Failed(message) if message.contains("(published) was handed back unrecorded (request, not_applied)")),
                "{failed:?}"
            );
            let snapshot = engine.status(id).unwrap();
            assert_eq!(snapshot.write, None);
            assert!(snapshot.result.is_none(), "nothing is retained beside the owned result");
            // D3-DEC03: the execution ended, and the result took over, from
            // what the execution held, exactly the structure its surviving
            // storage measures and the outcome capacity of the one item
            // outcome it keeps; the rest of both was released after the
            // storage it covered, and no started-continuation unit is held.
            let (structures, outcomes) = before.lock().unwrap().take().expect("observed at the call's return");
            let reader = owned_reader(&engine, id);
            let kept = crate::generated::result::structure_bytes(crate::generated::result::view(&reader).unwrap());
            assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "its surviving storage");
            assert!(0 < kept && kept < structures.bytes, "execution-only structure returned: {kept} of {structures:?}");
            assert!(outcomes.count > 1, "the execution held the outcomes of every item: {outcomes:?}");
            assert_eq!(
                engine.resources().in_use(Resource::Outcomes),
                Need::new(1, crate::durable::RECORDED_ITEM_BYTES),
                "the handed-back call's outcome alone"
            );
            for resource in [Resource::DatabaseRequests, Resource::Specifications, Resource::Codecs, Resource::Continuations] {
                assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
            }
            assert_eq!(engine.result_slots_taken(), 1, "the result's slot");
            assert_eq!(reader.state(), &failed);
            let outcome = interrupted(&reader);
            assert_eq!(outcome.operation_id, fx.operation().as_str());
            assert_eq!(
                outcome.outputs.iter().map(|output| (output.path.as_str(), output.state)).collect::<Vec<_>>(),
                [("out/set_jpg_q80.cbz", OutputState::Published), ("set_webp_q90.7z", OutputState::NotAttempted)]
            );
            assert_eq!(outcome.outputs[0].size_bytes, container(&members[0]).len() as u64);
            assert!(outcome.failure.as_deref().is_some_and(|failure| failure.contains("handed back unrecorded")));
            assert_eq!((outcome.registered, outcome.phase), (None, None));
            let unrecorded = outcome.unrecorded.as_ref().expect("the call's outcome is handed back");
            assert_eq!(unrecorded.operation, fx.operation().as_str());
            assert_eq!((unrecorded.first, unrecorded.outcomes.len()), (0, 1));
            assert_eq!(unrecorded.outcomes[0].state, ItemState::Applied, "the publication's actual outcome");
            assert_eq!(
                (unrecorded.recording.unresolved, unrecorded.recording.failure, unrecorded.recording.uncertain),
                (crate::jobs::writer::Unresolved::Request, Some(crate::persistence::Failure::Conflict), false)
            );
            let summary = unrecorded.summary();
            assert_eq!(summary["items"][0]["state"], "applied");
            assert_eq!(summary["recording"]["disposition"], "not_applied");
            assert!(boundary.try_recv().is_err(), "nothing reached the registration boundary");
            // Released only after recovery below acquired the operation and
            // settled it while the result was retained.
            reading = Some(reader);
        } else {
            let boundary = boundary.recv_timeout(WAIT).unwrap();
            wait_for(&engine, id, JobState::Succeeded);
            assert_eq!(
                boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
                [OutputState::Published, OutputState::Replaced]
            );
            assert_eq!(issued.load(Ordering::SeqCst), 2);
            assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
            assert_eq!(items(&fx)[0].detail, None, "recorded once, as issued");
            assert!(engine.join().settled());
            continue;
        }
        assert_eq!(issued.load(Ordering::SeqCst), 1, "nothing further is issued");
        let items = items(&fx);
        assert_eq!((items[0].state, items[0].detail.as_deref()), (ItemState::Uncertain, Some("another outcome")));
        assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
        assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"the archive CreatorCrate published");
        assert!(engine.owned_operations(GENERATION).is_empty());
        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(
            states(&fx),
            [
                (Effect::Publish, ItemState::Uncertain, true),
                (Effect::Capture, ItemState::NotApplied, false),
                (Effect::Replace, ItemState::NotApplied, false),
            ]
        );
        assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
        assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]), "kept");
        // Acknowledged while its reader is held: the reader keeps reading;
        // its drop frees the result, then what covered it.
        acknowledge(&engine, id);
        let reader = reading.expect("the result's reader");
        assert_eq!(interrupted(&reader).outputs.len(), 2);
        let kept = crate::generated::result::structure_bytes(crate::generated::result::view(&reader).unwrap());
        assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "its reader still holds it");
        assert_eq!(engine.result_slots_taken(), 1, "held while its reader is");
        drop(reader);
        for resource in [Resource::Structures, Resource::Outcomes, Resource::Continuations] {
            assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
        }
        assert_eq!(engine.result_slots_taken(), 0, "given back after its storage and coverage");
        assert!(engine.join().settled());
    }
}

/// G, F10: a job lost once a call was admitted, before or after it was
/// issued and before its outcome was recorded. The candidate was retained
/// before its admission, so losing the job removes nothing of it; the
/// records show the call admitted and unrecorded, and the existing recovery
/// takes it as possibly issued: uncertain, its path protected, its data
/// (the candidate, the captured incumbent) kept, nothing issued again. The
/// archive recorded before it is registered from its records.
#[test]
fn a_job_lost_between_admission_and_recording_leaves_its_evidence_to_recovery() {
    for at in [Point::Admitted(1), Point::Issued(1)] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = staging_engine(&fx, 2);
        let probe = observing(move |point, _, _| if point == at { Action::Lose } else { Action::Continue });
        let (id, _boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
        wait_for(&engine, id, JobState::Succeeded);
        assert!(engine.owned_operations(GENERATION).is_empty(), "{at:?}");
        assert_eq!(
            states(&fx),
            [
                (Effect::Publish, ItemState::Applied, true),
                (Effect::Capture, ItemState::Planned, true),
                (Effect::Replace, ItemState::Planned, true),
            ],
            "{at:?}"
        );
        let operation = fx.operation();
        let entries = operation_entries(&fx, operation.as_str());
        let candidate = entries.iter().find(|entry| entry.ends_with("/archive-1.7z"));
        let slot = entries.iter().find(|entry| entry.ends_with("/set_webp_q90.7z"));
        if at == Point::Admitted(1) {
            // Admitted, never issued: the retained candidate is whole.
            let candidate = candidate.unwrap_or_else(|| panic!("the candidate was removed: {entries:?}"));
            let dir = fx.scratch.path.join("native").join(format!("op-{}", operation.as_str()));
            assert_eq!(std::fs::read(dir.join(candidate)).unwrap(), container(&members[1]));
            assert!(slot.is_none());
            assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"the archive CreatorCrate published");
        } else {
            // Issued: the incumbent is in its slot, the replacement public.
            assert!(slot.is_some(), "{entries:?}");
            assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
        }
        let before = files(&fx.project());
        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        // The recorded publication is registered and so no longer
        // protected; the call taken as possibly issued stays protected and
        // unresolved.
        assert_eq!(
            states(&fx),
            [
                (Effect::Publish, ItemState::Applied, false),
                (Effect::Capture, ItemState::Uncertain, true),
                (Effect::Replace, ItemState::Uncertain, true),
            ],
            "{at:?}"
        );
        assert_eq!(fx.operations(), [("attention".to_owned(), None)], "{at:?}");
        let cbz = container(&members[0]);
        assert!(
            artifacts(&fx).iter().any(|row| row.1 == "out/set_jpg_q80.cbz" && row.2 == sha256(&cbz)),
            "{at:?}: the recorded publication is registered"
        );
        assert_eq!(files(&fx.project()), before, "{at:?}: nothing is issued again or reversed");
        assert_eq!(operation_entries(&fx, operation.as_str()), entries, "{at:?}: its data is kept");
        assert!(engine.join().settled());
    }
}

/// AR-04, WP3B-R1 F5: once the session's retirement closed physical issue,
/// an admitted archive's permit is refused: never issued, its items are
/// recorded known not applied, which lifts their protection, nothing
/// further is issued, and the completion commits as settlement during the
/// drain. Nothing public changed.
#[test]
fn an_issue_refused_by_retirement_is_recorded_never_issued() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let before = files(&fx.project());
    let (probe, reached, proceed) = pausing(Point::Admitted(0));
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    reached.recv_timeout(WAIT).unwrap();
    engine.shutdown_within(Duration::from_secs(30));
    proceed.send(()).unwrap();
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Cancelled);
    assert_eq!(
        boundary.physical,
        Physical::Finished {
            registration: None,
            after_registration: Phase::Cleanup
        }
    );
    assert_eq!(
        boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
        [OutputState::NotAttempted, OutputState::NotAttempted]
    );
    let items = items(&fx);
    assert_eq!(items[0].detail.as_deref(), Some("not issued: the session is retiring"));
    assert!(items.iter().all(|item| item.state == ItemState::NotApplied && !item.pending), "{items:?}");
    assert_eq!(files(&fx.project()), before);
    assert_eq!(operation_entries(&fx, &boundary.operation), [".creatorcrate-operation"]);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    assert!(engine.join().complete());
}

/// A continuation of its own whose one write reads a record through the
/// session's write owner, reporting how the write ended.
struct Reading {
    sender: Sender<String>,
}

impl Continuation for Reading {
    fn kind(&self) -> &'static str {
        "reading"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let needs = vec![(Resource::DatabaseRequests, Need::count(1))];
                Next::Await(self, crate::jobs::Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(reservation) => Next::Await(
                self,
                crate::jobs::Wait::Write {
                    class: crate::jobs::WriteClass::Ordinary,
                    reservation,
                },
            ),
            Completion::Written(written) => {
                self.sender.send(format!("{:?}", written.disposition())).unwrap();
                Next::Done(Ok(()))
            }
            other => Next::Done(Err(format!("{other:?}"))),
        }
    }

    fn write(&self, w: &crate::persistence::records::Write<'_>) -> Result<crate::jobs::Decision, crate::persistence::PersistenceError> {
        w.operation(&OperationId::parse(&"0".repeat(32)).unwrap()).map(|_| crate::jobs::Decision::none())
    }
}

/// E2C1-C3-R1 F2, E2D-B2-WP2 §15 N: the actual generated withholding. An
/// archive's call is admitted (its candidate retained, its item pending);
/// before its permit is asked for, the database's generation is rotated as a
/// managed Restore rotates it, and the write owner's next attempt (another
/// job's) finds the recording authority invalid and latches. The call's
/// permit is then refused as unrecordable: it is never issued, nothing
/// public changes, the call's items are handed back as never issued
/// (`not_applied`, "not issued: ...") beside the recording's typed
/// settlement (unresolved for its authority, the generation), and the job
/// ends failed, its ownership and reservations released. The durable records
/// keep the call admitted and protected (the withheld outcome could not be
/// recorded), and the retained candidate stays in the private directory.
#[test]
fn a_call_admitted_before_the_authority_was_found_invalid_is_withheld() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let before = files(&fx.project());
    let (probe, reached, proceed) = pausing(Point::Admitted(0));
    let (id, boundary) = run_owned(&engine, &fx, &codec, 1, &specification, Some(probe));
    reached.recv_timeout(WAIT).unwrap();
    assert_eq!(states(&fx)[0], (Effect::Publish, ItemState::Planned, true), "admitted");
    rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .execute(
            "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
            ["ffffffffffffffffffffffffffffffff"],
        )
        .unwrap();
    let (sender, read) = mpsc::channel();
    engine.submit(2, "8", Work::Continuation(Box::new(Reading { sender }))).unwrap();
    assert_eq!(read.recv_timeout(WAIT).unwrap(), "Unauthorized", "the write owner met the rotated generation");
    proceed.send(()).unwrap();

    let failed = terminal(&engine, id);
    assert!(matches!(&failed, JobState::Failed(_)), "{failed:?}");
    assert!(boundary.try_recv().is_err(), "nothing reached the registration boundary");
    let reader = owned_reader(&engine, id);
    assert_eq!(reader.state(), &failed);
    let outcome = interrupted(&reader);
    assert_eq!(
        outcome.outputs.iter().map(|output| output.state).collect::<Vec<_>>(),
        [OutputState::NotAttempted, OutputState::NotAttempted]
    );
    let unrecorded = outcome.unrecorded.as_ref().expect("the withheld call is handed back");
    assert_eq!((unrecorded.first, unrecorded.outcomes.len()), (0, 1));
    assert_eq!(unrecorded.outcomes[0].state, ItemState::NotApplied, "never issued");
    assert_eq!(
        unrecorded.outcomes[0].detail.as_deref(),
        Some("not issued: the recording authority is permanently invalid")
    );
    assert_eq!(
        (unrecorded.recording.unresolved, unrecorded.recording.failure, unrecorded.recording.uncertain),
        (crate::jobs::writer::Unresolved::Authority, Some(crate::persistence::Failure::Generation), false)
    );
    assert_eq!(files(&fx.project()), before, "nothing public changed");
    let recorded = rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .query_row(
            "SELECT state, pending FROM native_operation_items WHERE ordinal = 0",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .unwrap();
    assert_eq!(recorded, ("planned".to_owned(), true), "the records keep the call admitted and protected");
    let operation = fx.operation();
    assert!(
        operation_entries(&fx, operation.as_str()).iter().any(|entry| entry.ends_with("/archive-0.cbz")),
        "the retained candidate stays: {:?}",
        operation_entries(&fx, operation.as_str())
    );
    assert!(engine.owned_operations(GENERATION).is_empty());
    // The withheld item's outcome and the execution structure stay covered
    // by the result until it is acknowledged and its reader dropped.
    assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::new(1, crate::durable::RECORDED_ITEM_BYTES));
    acknowledge(&engine, id);
    assert!(engine.resources().in_use(Resource::Structures).bytes > 0, "the reader still holds it");
    drop(reader);
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// E2-R1 F8: the private directory cannot be held again once a replacement
/// was issued. Its outcome still stands and is recorded, the captured
/// incumbent's slot stays on disk, and nothing further is issued: the
/// archive after it is recorded never attempted, its staging removed. The
/// hold refusal is the test's own path's, given up when the test ends.
#[test]
fn a_directory_not_held_again_after_an_issued_replacement_issues_nothing_further() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let original = b"the archive CreatorCrate published".to_vec();
    let mut after = two_plans()[0].clone();
    after["path"] = json!("out/after.cbz");
    let specification =
        create_specification(json!([replacing(&fx, "held/refused.7z", &original), after]));
    let _refused = RefusedHold::of("held/refused.7z");
    let engine = staging_engine(&fx, 2);
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, None);
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    assert!(!boundary.directory, "the directory was not held again");
    assert_eq!(
        boundary.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(),
        [OutputState::Replaced, OutputState::NotAttempted]
    );
    assert_eq!(
        states(&fx),
        [
            (Effect::Capture, ItemState::Applied, true),
            (Effect::Replace, ItemState::Applied, true),
            (Effect::Publish, ItemState::NotApplied, false),
        ]
    );
    let slot = items(&fx)[0].retained_slot.clone().unwrap();
    let dir = fx.scratch.path.join("native").join(format!("op-{}", boundary.operation));
    assert_eq!(std::fs::read(dir.join(&slot).join("refused.7z")).unwrap(), original);
    assert_eq!(read(&fx, "held/refused.7z").unwrap(), container(&members[1]));
    assert!(read(&fx, "out/after.cbz").is_none());
    assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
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

/// F11: a successor that drops the staging result before it runs anything
/// gives everything up: the expendable staging is removed through its own
/// handles, the preparation stays `preparing` with nothing intended, and the
/// existing recovery clears it. Nothing public changed.
#[test]
fn a_staging_result_dropped_before_its_execution_is_left_to_recovery() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let before = files(&fx.project());
    let engine = staging_engine(&fx, 2);
    catalogue(&fx, &specification);
    let (dropped_tx, dropped) = mpsc::channel();
    let successor: Successor = Box::new(move |staged: Staged| {
        drop(staged);
        dropped_tx.send(()).unwrap();
        Box::new(Closing {
            ready: None,
            ledger: Arc::new(Ledger::new(Capacities::new(Resource::ALL.map(|r| (r, Capacity::counted(0, 0)))), || {})),
            sender: mpsc::channel().0,
        })
    });
    let id = submit_resumable(&engine, &fx, &codec, 1, &specification, successor);
    dropped.recv_timeout(WAIT).unwrap();
    let failed = terminal(&engine, id);
    assert_eq!(failed, JobState::Failed("nothing was handed over".to_owned()));
    assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
    assert!(fx.store().items(&fx.operation()).unwrap().is_empty());
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_nothing_reserved(&engine);
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
    assert!(fx.native().is_empty());
    assert_eq!(files(&fx.project()), before);
    assert!(engine.join().settled());
}

/// AR-01: from the first consequential effect of each call (a free archive's
/// link; a replacement's capture of its incumbent, then its link) through
/// the write owner's acceptance of the request recording the call's
/// outcomes, the issuing thread allocates nothing: the filesystem's result,
/// the outcome storage, the request and its identity were made before the
/// call was issued, and the ready queue and the owner's pending storage were
/// allocated with the engine. Counted by the test binary's allocator on the
/// issuing thread only (`crate::allocations`), so the write owner's thread,
/// SQLite and other tests are not counted.
#[test]
fn an_issued_call_allocates_nothing_until_its_recording_is_accepted() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let mut plans = two_plans();
    plans[0]["path"] = json!("out/measured_free.cbz");
    plans[1] = replacing(&fx, "measured_replaced.7z", b"the archive CreatorCrate published");
    let specification = create_specification(plans);
    let engine = staging_engine(&fx, 2);
    let free = allocations::prime("measured_free.cbz");
    let replaced = allocations::prime("measured_replaced.7z");
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, None);
    let boundary = boundary.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(
        boundary.outputs,
        [
            ("out/measured_free.cbz".to_owned(), OutputState::Published, None),
            ("measured_replaced.7z".to_owned(), OutputState::Replaced, None),
        ]
    );
    let measured = (allocations::measured(free), allocations::measured(replaced));
    eprintln!("allocations from the first effect to the accepted recording (free, replacement): {measured:?}");
    assert_eq!(measured, (Some(0), Some(0)));
    assert_eq!(
        states(&fx),
        [
            (Effect::Publish, ItemState::Applied, true),
            (Effect::Capture, ItemState::Applied, true),
            (Effect::Replace, ItemState::Applied, true),
        ]
    );
    assert!(engine.join().settled());
}

/// An actual filesystem error after the capture: once the incumbent is
/// captured, the destination directory refuses the replacement's link with
/// a real permission denial (not a constructed result). The capture stays
/// applied, recorded with its slot; the replacement is recorded not applied,
/// with the candidate it keeps and the error's classification and code; the
/// output reports the refusal's kind; and recovery restores the incumbent.
/// Requires an unprivileged identity, as root ignores the denial.
#[test]
fn an_actual_error_after_the_capture_is_recorded_with_both_kept() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[1]));
    let original = b"the archive CreatorCrate published".to_vec();
    let specification = create_specification(json!([replacing(&fx, "refused_after_capture.7z", &original)]));
    let engine = staging_engine(&fx, 2);
    let project = fx.project();
    let mode = std::fs::metadata(&project).unwrap().permissions();
    let (destination, locked) = (project.join("refused_after_capture.7z"), project.clone());
    // Takes the publication's final stop decision, after the capture freed
    // the name: from then on the directory refuses new names.
    let probe = Probe {
        decide: Some(Box::new(move || {
            if !destination.exists() {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            }
            Flow::Continue
        })),
        ..observing(|_, _, _| Action::Continue)
    };
    let measured = allocations::prime("refused_after_capture.7z");
    let (id, boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    let boundary = boundary.recv_timeout(WAIT);
    std::fs::set_permissions(&project, mode).unwrap();
    let boundary = boundary.unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    // From the capture to the accepted recording, the one allocation is the
    // failure's bounded text, obtained fallibly, which no outcome needs.
    let measured = allocations::measured(measured);
    eprintln!("allocations from the capture to the accepted recording after an actual error: {measured:?}");
    assert_eq!(measured, Some(1));

    assert_eq!(
        boundary.outputs,
        [("refused_after_capture.7z".to_owned(), OutputState::NotPublished, Some(FsErrorKind::Denied))]
    );
    assert_eq!(
        boundary.physical,
        Physical::Finished {
            registration: None,
            after_registration: Phase::Attention
        }
    );
    assert_eq!(
        states(&fx),
        [(Effect::Capture, ItemState::Applied, true), (Effect::Replace, ItemState::NotApplied, true)]
    );
    let items = items(&fx);
    let (slot, stage) = (items[0].retained_slot.clone().unwrap(), items[1].stage_name.clone().unwrap());
    let detail = items[1].detail.clone().unwrap_or_default();
    assert!(
        detail.contains("refused_after_capture.7z: permission denied (PermissionDenied: os error 13)"),
        "{detail}"
    );
    assert!(read(&fx, "refused_after_capture.7z").is_none(), "captured, nothing published");
    let dir = fx.scratch.path.join("native").join(format!("op-{}", boundary.operation));
    assert_eq!(std::fs::read(dir.join(&slot).join("refused_after_capture.7z")).unwrap(), original);
    assert_eq!(std::fs::read(dir.join(&stage)).unwrap(), container(&members[1]));

    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(read(&fx, "refused_after_capture.7z").unwrap(), original, "restored by recovery");
    assert_eq!(fx.operations()[0].0, "settled");
    assert!(fx.native().is_empty());
    assert!(engine.join().settled());
}

/// A free archive's job lost once its link was issued, before its outcome
/// was recorded: the records hold the call admitted and unrecorded, so the
/// existing recovery takes it as possibly issued: uncertain and protected,
/// the published file and the operation's private data kept, nothing issued
/// again or reversed.
#[test]
fn a_free_publication_lost_after_its_issue_is_left_uncertain_to_recovery() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let specification = create_specification(json!([two_plans()[0].clone()]));
    let engine = staging_engine(&fx, 2);
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let probe = observing(|point, _, _| if point == Point::Issued(0) { Action::Lose } else { Action::Continue });
    let (id, _boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    wait_for(&engine, id, JobState::Succeeded);
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_eq!(states(&fx), [(Effect::Publish, ItemState::Planned, true)]);
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    let operation = fx.operation();
    let entries = operation_entries(&fx, operation.as_str());
    let before = files(&fx.project());

    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(states(&fx), [(Effect::Publish, ItemState::Uncertain, true)]);
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert_eq!(files(&fx.project()), before, "nothing is issued again or reversed");
    assert_eq!(operation_entries(&fx, operation.as_str()), entries, "its data is kept");
    assert_eq!(artifacts(&fx), catalogued, "nothing is registered");
    assert!(engine.join().settled());
}

/// A job lost once an archive's candidate was held, retained, before its
/// admission was submitted: the records hold only the plan, never admitted,
/// so nothing is taken as issued. Nothing public changed, and the existing
/// recovery settles the operation from its records.
#[test]
fn a_job_lost_after_holding_a_candidate_before_its_admission_issues_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let before = files(&fx.project());
    let engine = staging_engine(&fx, 2);
    let probe = observing(|point, _, _| if point == Point::Held(0) { Action::Lose } else { Action::Continue });
    let (id, _boundary) = run(&engine, &fx, &codec, 1, &specification, Some(probe));
    wait_for(&engine, id, JobState::Succeeded);
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_eq!(
        states(&fx),
        [
            (Effect::Publish, ItemState::Planned, false),
            (Effect::Capture, ItemState::Planned, false),
            (Effect::Replace, ItemState::Planned, false),
        ]
    );
    assert_eq!(files(&fx.project()), before, "nothing was issued");
    let operation = fx.operation();
    let entries = operation_entries(&fx, operation.as_str());
    assert!(entries.iter().any(|entry| entry.ends_with("/archive-0.cbz")), "the held candidate is kept: {entries:?}");

    // Recovery takes nothing as issued: every item is settled not applied
    // and unprotected. The private data the lost job left in the operation
    // directory, the retained candidate and the other archive's staging, is
    // kept as residue of the settled operation, never removed unrecorded.
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved_with_residue".to_owned()))]);
    assert!(
        states(&fx).iter().all(|(_, state, pending)| *state == ItemState::NotApplied && !pending),
        "{:?}",
        states(&fx)
    );
    assert_eq!(operation_entries(&fx, operation.as_str()), entries, "kept as residue");
    assert_eq!(files(&fx.project()), before, "nothing is issued by recovery");
    assert_eq!(artifacts(&fx), catalogued, "nothing is registered");
    assert!(engine.join().settled());
}
