//! The shared cleanup (`crate::generated::cleanup`) after the live
//! registration of an actual resumable Archive execution and after the
//! recovered registration of the records such an execution left: real staged
//! archives, real publication, replacement, restoration, disposal and removal
//! in the project and native directories, real SQLite through the session's
//! write owner. Both entries end in the same continuation; its result is
//! reported by the job as it ends, after its ownership and reservations were
//! released. No process restart takes place: recovered work is a later job of
//! the same session.

use super::*;
use crate::filesystem::workspace::Flow;
use crate::generated::cleanup::{Cleanup, Disposals, End, Report};
use crate::generated::registration::{RecoveredSuccessor, enter};
use crate::jobs::Wait;
use crate::recovery::Condition;
use crate::recovery::job::Project;

/// What a cleanup reported as its job ended.
#[derive(Debug)]
struct Seen {
    kind: &'static str,
    end: String,
    settled: Option<(&'static str, bool)>,
    issued: usize,
    replayed: usize,
    conditions: Vec<Condition>,
    /// Conditions beyond those kept.
    more: usize,
    registration: Settlement,
    outputs: Option<Vec<OutputState>>,
    /// Whether the job still owned the operation when it reported.
    owned: bool,
}

fn reporting(sender: Sender<Seen>) -> Report {
    Box::new(move |execution, cleaned| {
        let owned = execution.own(GENERATION, cleaned.operation.as_str()).is_err();
        let settled = match cleaned.end {
            End::Settled { outcome, replayed } => Some((outcome, replayed)),
            _ => None,
        };
        let seen = Seen {
            kind: cleaned.kind.operation,
            end: format!("{}: {}", cleaned.end.name(), cleaned.end.detail()),
            settled,
            more: cleaned.more,
            issued: cleaned.issued,
            replayed: cleaned.replayed,
            conditions: cleaned.conditions,
            registration: cleaned.registration,
            outputs: cleaned.outputs.map(|outputs| outputs.iter().map(|output| output.state).collect()),
            owned,
        };
        sender.send(seen).unwrap();
        Ok(())
    })
}

/// The business disposition of generated outputs: a superseded incumbent's
/// retained original is a file disposed of.
fn generated() -> Disposals {
    Arc::new(crate::generated::disposition)
}

fn none() -> Disposals {
    Arc::new(|_, _| None)
}

/// The live execution of `specification`, registered and then cleaned up.
fn cleaned_live(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    dispositions: Disposals,
    probe: Option<Probe>,
) -> (u64, Receiver<Seen>) {
    let (sender, seen) = mpsc::channel();
    let successor: crate::generated::registration::Successor =
        Box::new(move |registration| Box::new(Cleanup::live(registration, dispositions, reporting(sender))));
    let id = submit(engine, fx, codec, submission, specification, registering(successor), probe);
    (id, seen)
}

/// Project "7"'s scope grant, as the recovery composition opens it.
fn scope(fx: &Staging7) -> Arc<crate::durable::Scope> {
    let project = Project {
        id: 7,
        directory: "7-p".to_owned(),
        archived: false,
    };
    Arc::new(fx.composition.project_scope(&project, 1 << 20).unwrap())
}

/// Project "7"'s scope grant with a native area whose directory is gone
/// (as `recovery::tests` makes one): storage that does not answer, never a
/// missing directory.
fn unreachable_scope(fx: &Staging7) -> Arc<crate::durable::Scope> {
    let gone = fx.scratch.path.join("gone");
    std::fs::create_dir(&gone).unwrap();
    let dir = cap_std::fs::Dir::open_ambient_dir(&gone, cap_std::ambient_authority()).unwrap();
    let area = crate::filesystem::workspace::WorkspaceArea::new(dir, gone.clone(), "native", 1 << 20);
    std::fs::remove_dir(&gone).unwrap();
    let root = crate::filesystem::workspace::ContainedRoot::open_ambient(&fx.project()).unwrap();
    Arc::new(crate::durable::Scope::grant(Some(7), "projects".to_owned(), root, area))
}

fn cleaning(scope: Arc<crate::durable::Scope>, dispositions: Disposals, sender: Sender<Seen>) -> RecoveredSuccessor {
    Box::new(move |recovered| Box::new(Cleanup::recovered(recovered, scope, 1 << 20, dispositions, reporting(sender))))
}

/// A synchronous recovery job of project "7" that enters the recovered
/// registration and cleanup of `operation` as a protected job of its own.
fn recovered(engine: &Engine, fx: &Staging7, submission: u64, operation: &str, dispositions: Disposals) -> Receiver<Seen> {
    recovered_under(engine, fx, submission, operation, dispositions, scope(fx))
}

/// [`recovered`], its cleanup acting under `scope`.
fn recovered_under(
    engine: &Engine,
    fx: &Staging7,
    submission: u64,
    operation: &str,
    dispositions: Disposals,
    scope: Arc<crate::durable::Scope>,
) -> Receiver<Seen> {
    let (sender, seen) = mpsc::channel();
    let successor = cleaning(scope, dispositions, sender);
    let database = fx.scratch.path.join("app.db");
    let operation = OperationId::parse(operation).unwrap();
    let (entered_tx, entered) = mpsc::channel();
    engine
        .submit(
            submission,
            "7",
            Work::Test(Box::new(move |execution| {
                let store = crate::persistence::Store::open_expecting(&database, GENERATION).map_err(|e| e.to_string())?;
                let entered = enter(execution, &store, &crate::archive::CREATE, &operation, successor);
                entered_tx.send(entered.map_err(|refused| refused.to_string())).unwrap();
                Ok(())
            })),
        )
        .unwrap();
    entered.recv_timeout(WAIT).unwrap().unwrap();
    seen
}

/// A job whose live registration failed for a reason that persists: the
/// round stays `registering`, every member protected. Returns its operation.
fn left_registering(engine: &Engine, fx: &Staging7, codec: &Arc<Codec>, specification: &[u8]) -> String {
    let (sender, received) = mpsc::channel();
    let failing = Register::injecting(boundary(sender), Box::new(|_| Some(persistent())));
    let id = submit(engine, fx, codec, 1, specification, failing, None);
    let failed = received.recv_timeout(WAIT).unwrap();
    wait_for(engine, id, JobState::Succeeded);
    assert!(matches!(failed.settlement, Settlement::Persistent { shared: false, .. }), "{:?}", failed.settlement);
    failed.operation
}

fn released(engine: &Engine) {
    for resource in [Resource::Continuations, Resource::DatabaseRequests, Resource::Outcomes, Resource::Structures] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
    }
    assert!(engine.observer().owned_operations(GENERATION).is_empty());
}

fn slot_path(fx: &Staging7, operation: &str, slot: &str) -> std::path::PathBuf {
    fx.scratch.path.join("native").join(format!("op-{operation}")).join(slot)
}

fn replacing(fx: &Staging7, path: &str, bytes: &[u8]) -> Value {
    fx.write(path, bytes);
    let mut plan = two_plans()[1].clone();
    plan["path"] = json!(path);
    plan["incumbent"] = incumbent(fx, path);
    plan
}

/// E2D-B2-WP2 §15 A, C, L, O: the live registration of an actual execution
/// that published one archive and replaced an incumbent, and the recovered
/// registration of the same records left `registering` by a persistent
/// failure, both end in the one cleanup continuation. Each registers once,
/// then disposes of the superseded incumbent as the generated disposition
/// authorizes it under the complete standing of its committed round, under
/// the job's permit for exactly that disposal, removes the operation
/// directory under its own permit and records the settlement `resolved` as
/// an exact transition. The published files are untouched; nothing is
/// issued twice; the job holds no worker while the write owner records, and
/// its ownership and reservations are released when it ends. The live result
/// carries the execution's outputs; the recovered one has none made up.
#[test]
fn live_and_recovered_registrations_are_cleaned_up_by_the_one_continuation() {
    // Live.
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let (id, seen) = cleaned_live(&engine, &fx, &codec, 1, &specification, generated(), None);
    let seen = seen.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert!(matches!(seen.registration, Settlement::Committed { replayed: false, .. }), "{seen:?}");
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert_eq!((seen.issued, seen.replayed), (2, 0), "the disposal and the directory, once each");
    assert_eq!(seen.outputs, Some(vec![OutputState::Published, OutputState::Replaced]));
    assert!(!seen.owned, "the ownership was released before the result was reported");
    assert_eq!((seen.kind, seen.more), ("archive_create", 0));
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(fx.native().is_empty(), "nothing private is left: {:?}", fx.native());
    let (cbz, sevenz) = (container(&members[0]), container(&members[1]));
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), cbz);
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), sevenz);
    let operation = fx.operation();
    assert!(items(&fx, operation.as_str()).iter().all(|item| !item.pending && item.retained_slot.is_none()));
    released(&engine);
    assert!(engine.join().settled());

    // Recovered.
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let operation = left_registering(&engine, &fx, &codec, &specification);
    let slot = items(&fx, &operation)[1].retained_slot.clone().unwrap();
    assert!(slot_path(&fx, &operation, &slot).exists());
    let calls = fx.calls();
    let seen = recovered(&engine, &fx, 2, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert!(matches!(seen.registration, Settlement::Committed { replayed: false, .. }), "{seen:?}");
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert_eq!((seen.issued, seen.replayed), (2, 0));
    assert_eq!(seen.outputs, None, "a recovered operation has no outputs made up");
    assert!(!seen.owned);
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(!slot_path(&fx, &operation, &slot).exists());
    assert!(fx.native().is_empty());
    assert_eq!(fx.calls(), calls, "no codec run again");
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    eventually("every job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// Everything a cleanup's result holds of the domain, as text, and where its
/// outputs' storage is.
fn described(cleaned: &crate::generated::cleanup::Cleaned) -> (String, Option<usize>) {
    let text = format!(
        "{:?} | {:?} | {:?} | {} {} | {:?} | {} | {} {} | {:?} | {:?}",
        cleaned.operation.as_str(),
        cleaned.registration,
        cleaned.end,
        cleaned.issued,
        cleaned.replayed,
        cleaned.conditions,
        cleaned.more,
        cleaned.observed,
        cleaned.submitted,
        cleaned.rounds,
        cleaned.outputs,
    );
    (text, cleaned.outputs.as_ref().map(|outputs| outputs.as_ptr() as usize))
}

/// What [`owned_and_follow_on`] measured of the execution structure
/// (`Resource::Structures`) and the started continuations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FollowOn {
    /// What the engine's ordinary share of the execution structure holds.
    ordinary: u64,
    /// A's whole execution structure, as its cleanup's report received it,
    /// and the part its installed result keeps.
    a_full: u64,
    a_kept: u64,
    /// The same of the follow-on B.
    b_full: u64,
    b_kept: u64,
    /// In use while B's cleanup reported, before B's result was installed:
    /// A's retained result and B's whole execution, at once.
    b_structures: Need,
    b_continuations: Need,
}

/// An engine of [`staging_limits`] with exactly two result slots, one
/// ordinary started-continuation unit (and one protected) and `ordinary`
/// bytes of the execution structure's ordinary share beside its provisional
/// protected share: isolated test capacities, which redefine nothing.
fn follow_on_engine(fx: &Staging7, ordinary: u64) -> Arc<Engine> {
    let mut limits = staging_limits(1);
    limits.result_slots = 2;
    let provisional = crate::jobs::capacities(&limits);
    let protected = provisional.get(Resource::Structures).protected;
    let capacities = provisional.with(Resource::Continuations, Capacity::counted(2, 1)).with(
        Resource::Structures,
        Capacity {
            total: Need::new(0, ordinary + protected.bytes),
            protected,
        },
    );
    started(fx, Engine::with_capacities(limits, Arc::new(std::time::Instant::now), capacities).unwrap())
}

/// D3-1 normal result: the live cleanup's complete result becomes the job's
/// owned result through the shared report (`generated::result::report`),
/// moved, never copied: the same outputs' storage and every domain fact the
/// report received. Its coverage is the part of the execution structure its
/// surviving storage measures, split from what the report received; the
/// rest is released once the result is installed, after the steps it
/// counted, and nothing more is reserved. Once the job is terminal only the
/// result's coverage and slot stay held, no started-continuation unit; its
/// acknowledgement and its reader's drop release them, the slot last.
///
/// D3-DEC06, D3-1 R1-NBF-1: while that complete result stays retained, a
/// follow-on live generated execution B runs through the same chain to its
/// own result. With the provisional capacities there is room to spare, so
/// that alone would not tell a retained result keeping only its surviving
/// part from one keeping its whole execution. The second run's isolated
/// capacities leave no spare: the ordinary share of the execution structure
/// is exactly A's surviving part and B's whole execution, less than A's
/// whole execution and B's; a single ordinary started-continuation unit,
/// which A returned as it ended; and exactly two result slots. B still
/// completes, its execution and A's retained result reserved at once, and
/// each result is released exactly when its own lifetime ends.
#[test]
fn a_live_cleanup_hands_its_complete_result_to_the_jobs_owned_result() {
    let spare = owned_and_follow_on(|fx| staging_engine(fx, 1));
    println!("NBF-1 spare: {spare:?}");
    let available = spare.a_kept + spare.b_full;
    let constrained = owned_and_follow_on(|fx| follow_on_engine(fx, available));
    println!("NBF-1 constrained: {constrained:?}");
    assert_eq!(constrained.ordinary, available);
    assert!(spare.ordinary > spare.a_full + spare.b_full, "the provisional share has room to spare: {spare:?}");
    // surviving_A + execution_B <= available < full_execution_A + execution_B,
    // in the constrained run's own measurements.
    assert!(constrained.a_kept + constrained.b_full <= available, "{constrained:?}");
    assert!(available < constrained.a_full + constrained.b_full, "{constrained:?}");
    assert!(constrained.a_kept < constrained.a_full);
    // While B's cleanup reported, A's retained result and B's whole
    // execution were reserved at once, and nothing else: exactly the share.
    assert_eq!(constrained.b_structures, Need::new(0, constrained.a_kept + constrained.b_full));
    // B's job held the only ordinary unit; A's result holds none.
    assert_eq!(constrained.b_continuations, Need::count(1));
    assert_eq!(
        (constrained.a_full, constrained.a_kept, constrained.b_full, constrained.b_kept),
        (spare.a_full, spare.a_kept, spare.b_full, spare.b_kept),
        "the same chains measure the same under either capacity"
    );
}

/// A's live execution to its retained owned result, then the follow-on B to
/// its own, on the engine `engine` makes (see
/// [`a_live_cleanup_hands_its_complete_result_to_the_jobs_owned_result`]).
fn owned_and_follow_on(engine: impl FnOnce(&Staging7) -> Arc<Engine>) -> FollowOn {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = engine(&fx);
    let capacity = engine.resources().capacities().get(Resource::Structures);
    let ordinary = capacity.total.bytes - capacity.protected.bytes;
    catalogue(&fx, &specification);
    let (sender, handed) = mpsc::channel();
    let shared = crate::generated::result::report();
    let report: Report = Box::new(move |execution, cleaned| {
        let structure = cleaned.structure.as_ref().map(|structure| structure.holds(Resource::Structures));
        sender.send((described(&cleaned), structure)).unwrap();
        shared(execution, cleaned)
    });
    let successor: crate::generated::registration::Successor =
        Box::new(move |registration| Box::new(Cleanup::live(registration, generated(), report)));
    let id = submit_owning(&engine, &fx, &codec, 1, &specification, publishing(registering(successor)));
    let ((at_handoff, outputs_at), structure) = handed.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let structure = structure.expect("the live execution's structure is handed over");
    assert!(structure.bytes > 0);
    for resource in [
        Resource::DatabaseRequests,
        Resource::Outcomes,
        Resource::Specifications,
        Resource::Codecs,
        Resource::Continuations,
    ] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
    }
    assert!(engine.observer().owned_operations(GENERATION).is_empty(), "no live authority is kept for it");
    assert!(engine.status(id).unwrap().result.is_none());

    let reader = owned_reader(&engine, id);
    assert_eq!(reader.state(), &JobState::Succeeded);
    let view = crate::generated::result::view(&reader).expect("the job's owned result");
    let kept = crate::generated::result::structure_bytes(view);
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "its surviving storage");
    assert!(0 < kept && kept < structure.bytes, "execution-only structure returned: {kept} of {structure:?}");
    assert_eq!(engine.result_slots_taken(), 1);
    let crate::generated::result::Generated::Cleaned(cleaned) = view else {
        panic!("the job's owned result is not the cleanup's");
    };
    let (retained, outputs) = described(cleaned);
    assert_eq!(retained, at_handoff, "every domain fact as the report received it");
    assert_eq!(outputs, outputs_at, "the outputs moved, never copied");
    assert!(cleaned.structure.is_none(), "its coverage is the owner's");
    assert!(matches!(cleaned.registration, Settlement::Committed { replayed: false, .. }));
    assert!(matches!(cleaned.end, End::Settled { outcome: "resolved", replayed: false }));
    assert_eq!(
        cleaned.outputs.as_ref().unwrap().iter().map(|output| (output.path.as_str(), output.state)).collect::<Vec<_>>(),
        [("out/set_jpg_q80.cbz", OutputState::Published), ("set_webp_q90.7z", OutputState::Replaced)]
    );
    assert_eq!(cleaned.outputs.as_ref().unwrap()[1].size_bytes, container(&members[1]).len() as u64);
    assert_eq!(cleaned.operation.as_str(), fx.operation().as_str());

    // D3-DEC06: while that complete result stays retained, unacknowledged
    // and read, a follow-on live generated execution, with another slot
    // free, runs through the same chain to its own result; each keeps only
    // its own surviving part, and no started-continuation unit.
    assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default(), "A returned its unit");
    let mut plan = two_plans()[0].clone();
    plan["path"] = json!("out/follow_on.cbz");
    let follow_specification = create_specification(json!([plan]));
    catalogue(&fx, &follow_specification);
    let (follow_tx, follow_handed) = mpsc::channel();
    let follow_ledger = Arc::clone(engine.resources());
    let follow_shared = crate::generated::result::report();
    let follow_report: Report = Box::new(move |execution, cleaned| {
        let structure = cleaned.structure.as_ref().map(|structure| structure.holds(Resource::Structures));
        let in_use = (
            follow_ledger.in_use(Resource::Structures),
            follow_ledger.in_use(Resource::Continuations),
        );
        follow_tx.send((structure, in_use)).unwrap();
        follow_shared(execution, cleaned)
    });
    let follow_successor: crate::generated::registration::Successor =
        Box::new(move |registration| Box::new(Cleanup::live(registration, generated(), follow_report)));
    let follow = submit_owning(
        &engine,
        &fx,
        &codec,
        2,
        &follow_specification,
        publishing(registering(follow_successor)),
    );
    let (follow_structure, (b_structures, b_continuations)) = follow_handed.recv_timeout(WAIT).unwrap();
    let follow_structure = follow_structure.expect("the follow-on's structure is handed over");
    wait_for(&engine, follow, JobState::Succeeded);
    assert_eq!(engine.result_slots_taken(), 2);
    let follow_reader = owned_reader(&engine, follow);
    let follow_view = crate::generated::result::view(&follow_reader).expect("the follow-on's owned result");
    let follow_kept = crate::generated::result::structure_bytes(follow_view);
    assert!(0 < follow_kept && follow_kept < follow_structure.bytes);
    let crate::generated::result::Generated::Cleaned(follow_cleaned) = follow_view else {
        panic!("the follow-on's owned result is not the cleanup's");
    };
    assert!(matches!(follow_cleaned.end, End::Settled { outcome: "resolved", replayed: false }));
    assert_eq!(
        follow_cleaned.outputs.as_ref().unwrap().iter().map(|output| (output.path.as_str(), output.state)).collect::<Vec<_>>(),
        [("out/follow_on.cbz", OutputState::Published)]
    );
    assert_ne!(follow_cleaned.operation.as_str(), cleaned.operation.as_str());
    assert_eq!(read(&fx, "out/follow_on.cbz").unwrap(), container(&members[0]));
    // A's result, read and unacknowledged throughout, is unchanged.
    assert_eq!(described(cleaned).0, at_handoff);
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept + follow_kept));
    assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
    acknowledge(&engine, follow);
    drop(follow_reader);
    assert_eq!(engine.result_slots_taken(), 1);
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept));

    acknowledge(&engine, id);
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "its reader still holds it");
    assert_eq!(engine.result_slots_taken(), 1);
    drop(reader);
    released(&engine);
    assert_eq!(engine.result_slots_taken(), 0);
    assert!(engine.join().settled());
    FollowOn {
        ordinary,
        a_full: structure.bytes,
        a_kept: kept,
        b_full: follow_structure.bytes,
        b_kept: follow_kept,
        b_structures,
        b_continuations,
    }
}

/// D3-1 R1-NBF-2: a structural reservation of exactly what the corrected
/// check requires before any effect (the representation as it begins, and
/// the bounded detail each staged output's result can still be given) covers
/// the actual chain to its installed result. The CBZ's admission is refused
/// once its candidate is held, its result given a bounded detail then; the
/// 7z still replaces its incumbent independently. The reservation moves on
/// whole through the registration and the cleanup, the complete result is
/// installed within it, the rest is released, and the result's
/// acknowledgement and its reader's drop release everything.
#[test]
fn a_late_bounded_detail_is_covered_through_the_live_chain_to_the_installed_result() {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    catalogue(&fx, &specification);
    rusqlite::Connection::open(fx.scratch.path.join("app.db"))
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
             VALUES (900, 7, 'out/set_jpg_q80.cbz', 'cbz', 'archives', 'standalone', 'x', 0)",
        )
        .unwrap();
    let (values_tx, values) = mpsc::channel();
    let (sender, handed) = mpsc::channel();
    let shared = crate::generated::result::report();
    let report: Report = Box::new(move |execution, cleaned| {
        sender.send(cleaned.structure.as_ref().map(|structure| structure.holds(Resource::Structures))).unwrap();
        shared(execution, cleaned)
    });
    let successor: crate::generated::registration::Successor =
        Box::new(move |registration| Box::new(Cleanup::live(registration, generated(), report)));
    let registrar = registering(successor);
    let staging: Successor = Box::new(move |staged: Staged| {
        Box::new(staged.publication(registrar).structured(move |reserved, held, required| {
            values_tx.send((reserved, held, required)).unwrap();
            required
        }))
    });
    let id = submit_owning(&engine, &fx, &codec, 1, &specification, staging);
    let (reserved, held, required) = values.recv_timeout(WAIT).unwrap();
    let structure = handed.recv_timeout(WAIT).unwrap().expect("the live execution's structure is handed over");
    wait_for(&engine, id, JobState::Succeeded);
    let detail = crate::specification::allocation(crate::durable::MAX_DETAIL_BYTES as u64);
    assert_eq!(required - held, 2 * detail);
    assert!(required < reserved, "{required} of {reserved}");
    assert_eq!(structure, Need::new(0, required), "the reservation moved on whole");

    let reader = owned_reader(&engine, id);
    let view = crate::generated::result::view(&reader).expect("the job's owned result");
    let kept = crate::generated::result::structure_bytes(view);
    println!("NBF-2 sufficient: reserved {reserved}, held {held}, required {required}, installed result {kept}");
    assert!(0 < kept && kept <= required, "{kept} of {required}");
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "the rest was released");
    assert_eq!(engine.result_slots_taken(), 1);
    let crate::generated::result::Generated::Cleaned(cleaned) = view else {
        panic!("the job's owned result is not the cleanup's");
    };
    let outputs = cleaned.outputs.as_ref().unwrap();
    assert_eq!(
        outputs.iter().map(|output| (output.path.as_str(), output.state, output.reason)).collect::<Vec<_>>(),
        [
            ("out/set_jpg_q80.cbz", OutputState::NotPublished, Some(FsErrorKind::NotAdmitted)),
            ("set_webp_q90.7z", OutputState::Replaced, None),
        ]
    );
    let late = outputs[0].detail.as_ref().expect("the refused admission's detail");
    assert!(late.starts_with("not authorized: a generated artifact is now recorded"), "{late}");
    assert!(late.capacity() <= crate::durable::MAX_DETAIL_BYTES, "{}", late.capacity());
    assert!(outputs[1].detail.is_none());
    assert!(matches!(cleaned.end, End::Settled { outcome: "resolved", replayed: false }), "{:?}", cleaned.end);
    assert!(!fx.project().join("out").exists(), "nothing of the refused admission was attempted");
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(fx.native().is_empty(), "{:?}", fx.native());

    acknowledge(&engine, id);
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::new(0, kept), "its reader still holds it");
    drop(reader);
    released(&engine);
    assert_eq!(engine.result_slots_taken(), 0);
    assert!(engine.join().settled());
}

/// §15 B, F: an incumbent captured for a replacement that a stop then kept
/// from publishing (the actual execution's final stop decision). With the
/// destination free, the cleanup restores the original there by a
/// no-replace move under its own permit, then removes the candidate stage
/// the restoration made unneeded, at most once, and the directory, and
/// settles. With the destination occupied by another entry at the time, the
/// restoration is refused: the occupant and the original in its slot are
/// both kept, the candidate is not removed (its original is not restored),
/// the path stays protected, and the operation stays in `attention`,
/// unsettled.
#[test]
fn a_restoration_never_replaces_an_occupant_and_a_free_one_restores_the_original() {
    for occupied in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[1]));
        let original = b"the archive CreatorCrate published".to_vec();
        let specification = create_specification(json!([replacing(&fx, "set_webp_q90.7z", &original)]));
        catalogue(&fx, &specification);
        let catalogued = artifacts(&fx);
        let engine = staging_engine(&fx, 1);
        // Stops once the capture has freed the destination, at the
        // replacement's publication; another entry takes the path then.
        let destination = fx.project().join("set_webp_q90.7z");
        let probe = Probe {
            decide: Some(Box::new(move || {
                if destination.exists() {
                    return Flow::Continue;
                }
                if occupied {
                    std::fs::write(&destination, b"another entry").unwrap();
                }
                Flow::Stop
            })),
            ..observing(|_, _, _| Action::Continue)
        };
        let (id, seen) = cleaned_live(&engine, &fx, &codec, 1, &specification, generated(), Some(probe));
        let seen = seen.recv_timeout(WAIT).unwrap();
        wait_for(&engine, id, JobState::Succeeded);
        assert_eq!(seen.registration, Settlement::NotRequired, "{occupied}");
        assert_eq!(seen.outputs, Some(vec![OutputState::Stopped]), "{occupied}");
        let operation = fx.operation();
        if occupied {
            assert_eq!(seen.end.split(':').next(), Some("unresolved"), "{seen:?}");
            assert!(
                seen.conditions.iter().any(|c| matches!(c, Condition::RestorationRefused { ordinal: 0, .. })),
                "{seen:?}"
            );
            assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"another entry", "the occupant is kept");
            let items = items(&fx, operation.as_str());
            let slot = items[0].retained_slot.clone().unwrap();
            let kept = slot_path(&fx, operation.as_str(), &slot).join("set_webp_q90.7z");
            assert_eq!(std::fs::read(kept).unwrap(), original, "the original is kept in its slot");
            assert!(items[0].pending && items[0].retained_kind.is_some(), "{items:?}");
            assert!(items[1].stage_name.is_some() && items[1].stage_length.is_some(), "the candidate is kept");
            assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
            assert_eq!(seen.issued, 1, "the restoration was issued once and refused by the occupant");
        } else {
            assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
            assert_eq!(seen.issued, 3, "the restoration, the candidate and the directory");
            assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), original, "restored");
            assert!(fx.native().is_empty(), "{:?}", fx.native());
            assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        }
        assert_eq!(artifacts(&fx), catalogued, "nothing is registered");
        released(&engine);
        assert!(engine.join().settled());
    }
}

/// EA-14: a recovered restoration is never issued beside a live read of the
/// path it restores. A recovery job takes its project's grant, so while a
/// phased job holds a footprint reading that path the recovery stays queued,
/// holding nothing; once the read is released it runs, claims the
/// restoration's write and restores the original.
#[test]
fn a_recovered_restoration_is_never_issued_beside_a_reader_of_its_path() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[1]));
    let original = b"the archive CreatorCrate published".to_vec();
    let specification = create_specification(json!([replacing(&fx, "set_webp_q90.7z", &original)]));
    catalogue(&fx, &specification);
    let engine = staging_engine(&fx, 3);
    // The live restoration is refused by an occupant, leaving it to recovery.
    let destination = fx.project().join("set_webp_q90.7z");
    let probe = Probe {
        decide: Some(Box::new(move || {
            if destination.exists() {
                return Flow::Continue;
            }
            std::fs::write(&destination, b"another entry").unwrap();
            Flow::Stop
        })),
        ..observing(|_, _, _| Action::Continue)
    };
    let (id, seen) = cleaned_live(&engine, &fx, &codec, 1, &specification, generated(), Some(probe));
    let seen = seen.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(seen.end.split(':').next(), Some("unresolved"), "{seen:?}");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    std::fs::remove_file(fx.project().join("set_webp_q90.7z")).unwrap();

    let (held_tx, held) = mpsc::channel();
    let (release, released_rx) = mpsc::channel::<()>();
    let reader = Reading {
        footprint: Arc::new(Read {
            path: "set_webp_q90.7z",
            names: fx.composition.names(),
            released: std::sync::atomic::AtomicBool::new(false),
        }),
        held: held_tx,
        release: released_rx,
    };
    let reading = engine.submit_gated(2, "7", Work::Continuation(Box::new(reader))).unwrap().id;
    let token = waiting_token(&engine, reading);
    engine
        .proceed(reading, &token, Some(Declared { bytes: 2, paths: 1 }), 0, b"{}", true)
        .unwrap();
    held.recv_timeout(WAIT).unwrap();

    let recovery = submit_recovery(&fx, &engine, 3, json!({ "action": "check" }));
    eventually("the recovery is held by the reader's footprint", || {
        engine.status(recovery).unwrap().state == JobState::Queued && engine.project_free_for(recovery) == Some(false)
    });
    assert!(!fx.project().join("set_webp_q90.7z").exists(), "nothing restored beside the read");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);

    release.send(()).unwrap();
    wait_for(&engine, reading, JobState::Succeeded);
    let check = settled(&engine, recovery);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), original, "restored once the read ended");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(engine.authority_waiters(), (0, 0));
    released(&engine);
    assert!(engine.join().settled());
}

/// The restoration of [`a_restoration_never_replaces_an_occupant_and_a_free_one_restores_the_original`]
/// with a free destination, by an engine whose write owner's store loses the
/// confirmation of the write `lost` names, counted from the last of `writes`
/// (`None` loses none). Returns what the cleanup reported, the write owner's
/// attempts and the fixture.
fn restored_losing(lost: Option<(usize, usize)>) -> (Seen, u64, Staging7) {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[1]));
    let original = b"the archive CreatorCrate published".to_vec();
    let specification = create_specification(json!([replacing(&fx, "set_webp_q90.7z", &original)]));
    catalogue(&fx, &specification);
    let mut store = fx.store();
    if let Some((position, writes)) = lost {
        let mut pattern = vec![false; writes];
        pattern[writes - position] = true;
        store.lose_confirmations(&pattern);
    }
    let engine = Engine::new(staging_limits(1)).unwrap();
    engine.start_writer_with(store).unwrap();
    let engine = Arc::new(engine);
    let destination = fx.project().join("set_webp_q90.7z");
    let probe = Probe {
        decide: Some(Box::new(move || if destination.exists() { Flow::Continue } else { Flow::Stop })),
        ..observing(|_, _, _| Action::Continue)
    };
    let (id, seen) = cleaned_live(&engine, &fx, &codec, 1, &specification, generated(), Some(probe));
    let seen = seen.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    released(&engine);
    let attempts = engine.writer_stats().unwrap().attempts;
    assert!(engine.join().settled());
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), original, "restored once");
    (seen, attempts, fx)
}

/// E2D-B2-WP3-C1 (WP3-R1 J3: the lost planning confirmation beyond
/// disposal): the cleanup restores an original, removes the candidate stage
/// the restoration made unneeded, and removes the directory. Whichever of
/// its last writes commits and loses its confirmation, including each
/// action's planning, the write owner attempts it once more and the cleanup
/// resumes an admitted action that was never issued, or recognizes one
/// already recorded: each action is issued exactly once, nothing is left,
/// and the operation settles `resolved`. Counted from the last write of an
/// identical run that lost nothing: the settlement (1), the directory's
/// planning (2), the candidate removal's recording (3) and planning (4),
/// the restoration's recording (5) and planning (6), and the write before
/// the cleanup (7). A lost recording or settlement is replayed; a lost
/// planning resumes the admitted action.
#[test]
fn a_lost_confirmation_never_issues_a_restoration_or_candidate_removal_again() {
    let (plain, writes, _) = restored_losing(None);
    assert_eq!((plain.settled, plain.issued), (Some(("resolved", false)), 3), "{plain:?}");
    let writes = usize::try_from(writes).unwrap();
    for (position, replayed) in [(1, 1), (2, 0), (3, 1), (4, 0), (5, 1), (6, 0), (7, 0)] {
        let (seen, attempts, fx) = restored_losing(Some((position, writes)));
        assert_eq!(seen.settled, Some(("resolved", position == 1)), "{position}: {seen:?}");
        assert_eq!(seen.replayed, replayed, "{position}: {seen:?}");
        assert_eq!(seen.issued, 3, "{position}: each action issued once: {seen:?}");
        assert_eq!(attempts, writes as u64 + 1, "{position}: the lost confirmation attempted once more");
        assert!(fx.native().is_empty(), "{position}: {:?}", fx.native());
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))], "{position}");
    }
}

/// §15 D, E: after an actual registration committed round 1 and a cleanup
/// without disposal authority left its superseded incumbent retained, the
/// records are made to contradict the operation's registration (by
/// statements): a refusal recorded beside round 1's receipt, then a receipt
/// of round 1 under another permit, then a later round refused under
/// another permit while round 1's receipt stands. In each case the recovered
/// registration finds the contradiction and the cleanup withholds every
/// action, even the disposal round 1's receipt alone would authorize: the
/// retained original, its slot, the records and the directory are as they
/// were. Removing the contradiction lets the same entry dispose and settle.
#[test]
fn contradicted_registration_evidence_withholds_every_cleanup_action() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let (id, seen) = cleaned_live(&engine, &fx, &codec, 1, &specification, none(), None);
    let seen = seen.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(seen.end.split(':').next(), Some("unresolved"), "{seen:?}");
    assert!(seen.conditions.iter().any(|c| matches!(c, Condition::Retained { ordinal: 1, .. })), "{seen:?}");
    let operation = fx.operation().as_str().to_owned();
    let permit = receipts(&fx)[0].2.clone();
    let slot = items(&fx, &operation)[1].retained_slot.clone().unwrap();
    let kept = slot_path(&fx, &operation, &slot).join("set_webp_q90.7z");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);

    let db = connection(&fx);
    let other = "cd".repeat(16);
    let refusal = |round: u32, permit: &str| {
        db.execute(
            "INSERT INTO native_registration_refusals
                 (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, ?2, ?3, 'contradicting', 0)",
            rusqlite::params![operation, round, permit],
        )
        .unwrap();
    };
    let contradictions: [(&str, Box<dyn Fn()>, Box<dyn Fn()>); 3] = [
        (
            "a refusal beside the receipt",
            Box::new(|| refusal(1, &permit)),
            Box::new(|| {
                db.execute("DELETE FROM native_registration_refusals", []).unwrap();
            }),
        ),
        (
            "the receipt under another permit",
            Box::new(|| {
                db.execute("UPDATE native_registration_receipts SET permit_token = ?1", [&other]).unwrap();
            }),
            Box::new(|| {
                db.execute("UPDATE native_registration_receipts SET permit_token = ?1", [&permit]).unwrap();
            }),
        ),
        (
            "a later round refused under another permit",
            Box::new(|| {
                db.execute(
                    "UPDATE native_operations SET registration_round = 2, permit_token = ?2 WHERE operation_id = ?1",
                    rusqlite::params![operation, "ab".repeat(16)],
                )
                .unwrap();
                refusal(2, &other);
            }),
            Box::new(|| {
                db.execute("DELETE FROM native_registration_refusals", []).unwrap();
                db.execute(
                    "UPDATE native_operations SET registration_round = 1, permit_token = ?2 WHERE operation_id = ?1",
                    rusqlite::params![operation, permit],
                )
                .unwrap();
            }),
        ),
    ];
    let mut submission = 2;
    for (case, contradict, restore) in &contradictions {
        contradict();
        let records = (fx.operations(), items(&fx, &operation));
        let seen = recovered(&engine, &fx, submission, &operation, generated()).recv_timeout(WAIT).unwrap();
        submission += 1;
        assert!(seen.end.starts_with("withheld"), "{case}: {seen:?}");
        assert!(seen.end.contains("contradicted"), "{case}: {seen:?}");
        assert_eq!(seen.issued, 0, "{case}");
        assert!(kept.exists(), "{case}: the retained original is kept");
        assert_eq!((fx.operations(), items(&fx, &operation)), records, "{case}: the records are unchanged");
        eventually("the entered job ended", || engine.summary().running == 0);
        released(&engine);
        restore();
    }
    let seen = recovered(&engine, &fx, submission, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert!(!kept.exists());
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    eventually("the entered job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// E2D-B2-WP3 §5, §17 A (WP2-R1 F1): the live registration of an actual
/// execution commits round 1, and before its cleanup plans anything a
/// refusal is recorded beside that receipt (by a statement, as the live
/// successor receives the registration). The registration's committed result
/// is earlier than the records the cleanup reads, so it never overwrites the
/// contradiction they now hold: every action is withheld, nothing is issued,
/// the superseded incumbent the generated disposition would otherwise dispose
/// of stays in its slot, protected, and the records are as the statement left
/// them. With the refusal removed, a recovered entry of the same operation
/// disposes of it and settles.
#[test]
fn a_contradiction_recorded_after_a_live_commit_withholds_its_cleanup() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let (sender, seen) = mpsc::channel();
    let database = fx.scratch.path.join("app.db");
    let successor: crate::generated::registration::Successor = Box::new(move |registration| {
        let db = rusqlite::Connection::open(&database).unwrap();
        db.busy_timeout(WAIT).unwrap();
        db.execute(
            "INSERT INTO native_registration_refusals
                 (operation_id, registration_round, permit_token, reason, refused_at)
             SELECT operation_id, registration_round, permit_token, 'inserted after the commit', 0
             FROM native_registration_receipts",
            [],
        )
        .unwrap();
        Box::new(Cleanup::live(registration, generated(), reporting(sender)))
    });
    let id = submit(&engine, &fx, &codec, 1, &specification, registering(successor), None);
    let seen = seen.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert!(matches!(seen.registration, Settlement::Committed { replayed: false, .. }), "{seen:?}");
    assert!(seen.end.starts_with("withheld") && seen.end.contains("contradicted"), "{seen:?}");
    assert_eq!((seen.issued, seen.replayed), (0, 0), "nothing was issued");
    assert!(!seen.owned);
    let operation = fx.operation().as_str().to_owned();
    let records = items(&fx, &operation);
    let slot = records[1].retained_slot.clone().unwrap();
    let kept = slot_path(&fx, &operation, &slot).join("set_webp_q90.7z");
    assert!(kept.exists(), "the superseded incumbent is kept");
    assert!(records[1].pending && records[1].retained_kind.is_some(), "and stays protected: {records:?}");
    let operations = fx.operations();
    assert!(operations.len() == 1 && operations[0].0 != "settled" && operations[0].1.is_none(), "{operations:?}");
    released(&engine);

    connection(&fx).execute("DELETE FROM native_registration_refusals", []).unwrap();
    let seen = recovered(&engine, &fx, 2, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert!(!kept.exists());
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    eventually("the entered job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// §15 G, I: an operation that published one archive and retains no
/// incumbent still needs one outcome for its directory's removal and its
/// settlement. Its registration hands over no outcome capacity; on an engine
/// whose outcome capacity could never cover one, the cleanup ends before
/// anything is issued with its shortfall typed, the operation left in
/// `cleanup`, unsettled, its directory in place, and its ownership and
/// reservations released (not a refusal and not a settlement). On an engine
/// with capacity, the same records are cleaned up: the directory removed
/// under its own permit and the operation settled.
#[test]
fn a_cleanup_short_of_capacity_issues_nothing_and_settles_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let specification = create_specification(json!([two_plans()[0].clone()]));
    let engine = staging_engine(&fx, 1);
    let operation = left_registering(&engine, &fx, &codec, &specification);
    assert!(engine.join().settled());
    let directory = fx.scratch.path.join("native").join(format!("op-{operation}"));

    // A registration that commits but whose cleanup cannot have its outcome.
    let (sender, seen) = mpsc::channel();
    let successor = cleaning(scope(&fx), generated(), sender);
    let engine = entry_engine(&fx, 1, &[(Resource::Outcomes, Capacity { total: Need::new(0, 0), protected: Need::new(0, 0) })]);
    let entry = Entering {
        operation: OperationId::parse(&operation).unwrap(),
        successor: Some(successor),
        authority: None,
        structure: None,
    };
    engine.submit(2, "7", Work::Continuation(Box::new(entry))).unwrap();
    let seen = seen.recv_timeout(WAIT).unwrap();
    assert!(matches!(seen.registration, Settlement::Committed { .. }), "{seen:?}");
    assert!(seen.end.starts_with("unreserved"), "{seen:?}");
    assert_eq!(seen.issued, 0);
    assert!(!seen.owned);
    assert_eq!(fx.operations(), [("attention".to_owned(), None)], "registered, never settled");
    assert!(directory.exists(), "nothing was removed");
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());

    let engine = staging_engine(&fx, 1);
    let seen = recovered(&engine, &fx, 3, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert!(matches!(seen.registration, Settlement::Committed { replayed: true, .. }), "{seen:?}");
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert_eq!(seen.issued, 1, "the directory alone, under its own permit");
    assert!(!directory.exists());
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// Records left `registering` by an actual execution that replaced an
/// incumbent, then recovered (registered and cleaned up) by an engine whose
/// write owner's store loses the confirmation of the commits `lost` names
/// (the test store's hook; `None` loses none). Returns what the cleanup
/// reported, the write owner's attempts, the operation and its slot.
fn recovered_losing(lost: Option<&dyn Fn(usize) -> Vec<bool>>, writes: usize) -> (Seen, u64, Staging7, String, std::path::PathBuf) {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let operation = left_registering(&engine, &fx, &codec, &specification);
    assert!(engine.join().settled());
    let slot = items(&fx, &operation)[1].retained_slot.clone().unwrap();
    let kept = slot_path(&fx, &operation, &slot).join("set_webp_q90.7z");
    let mut store = fx.store();
    if let Some(lost) = lost {
        store.lose_confirmations(&lost(writes));
    }
    let engine = Engine::new(staging_limits(1)).unwrap();
    engine.start_writer_with(store).unwrap();
    let engine = Arc::new(engine);
    let seen = recovered(&engine, &fx, 2, &operation, generated()).recv_timeout(WAIT).unwrap();
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);
    let attempts = engine.writer_stats().unwrap().attempts;
    assert!(engine.join().settled());
    (seen, attempts, fx, operation, kept)
}

/// §15 J, O: one of the cleanup's recordings commits and has its
/// confirmation lost (the test store's hook, one loss a run, since the
/// write owner then reopens its store): the disposal's result in one run,
/// the settlement in another. The write owner attempts it again, and the
/// exact transition recognizes its own committed result: replayed, nothing
/// issued again (the original disposed of once, the directory removed once),
/// and the operation reported settled only from the records. The positions
/// are those of an identical recovery that lost nothing: its last write is
/// the settlement, after the directory's planning and the disposal's
/// recording.
///
/// E2D-B2-WP3 §7 (R6, WP2-R1 F4), §17 C, D: a planning write that commits
/// the disposal's pre-issue withdrawal and loses its confirmation is
/// attempted again by the write owner. That attempt finds the item holding
/// exactly the withdrawal the continuation's own earlier attempt recorded,
/// under the job's continuous ownership and before any decision of it was
/// received, so the disposal was admitted and never issued: it is resumed
/// under its own permit, issued once, recorded and the operation settled
/// `resolved`, with no residue. The records alone would show only an
/// interrupted disposal, which is never issued again.
#[test]
fn lost_confirmations_are_replayed_without_issuing_anything_again() {
    let (plain, writes, ..) = recovered_losing(None, 0);
    assert_eq!((plain.settled, plain.issued), (Some(("resolved", false)), 2), "{plain:?}");
    let writes = usize::try_from(writes).unwrap();
    let losing = |position: usize| {
        move |writes: usize| {
            let mut lost = vec![false; writes];
            lost[writes - position] = true;
            lost
        }
    };
    for (position, settled) in [(3, false), (1, true)] {
        let lose = losing(position);
        let (seen, attempts, fx, _, kept) = recovered_losing(Some(&lose), writes);
        assert_eq!(seen.settled, Some(("resolved", settled)), "{position}: {seen:?}");
        assert_eq!((seen.issued, seen.replayed), (2, 1), "{position}: {seen:?}");
        assert_eq!(attempts, writes as u64 + 1, "{position}: the lost confirmation attempted once more");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert!(!kept.exists() && fx.native().is_empty(), "{position}");
    }

    // The disposal's planning: the first write after establishing and
    // registering, three before the settlement of the plain run.
    let planning = losing(4);
    let (seen, attempts, fx, operation, kept) = recovered_losing(Some(&planning), writes);
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert_eq!((seen.issued, seen.replayed), (2, 0), "the disposal once, then the directory: {seen:?}");
    assert_eq!(attempts, writes as u64 + 1, "the lost planning confirmation attempted once more");
    assert!(!kept.exists(), "the admitted disposal was resumed and issued once");
    let capture = &items(&fx, &operation)[1];
    assert!(capture.retained_slot.is_none() && capture.retained_kind.is_none(), "{capture:?}");
    assert!(!capture.pending, "{capture:?}");
    assert!(fx.native().is_empty(), "no residue: {:?}", fx.native());
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
}

/// §15 H: a private directory found absent on storage that answers is not
/// storage that did not answer. With the operation directory of a captured,
/// unrestored incumbent removed, the cleanup concludes only what absence
/// settles: the retained original is reported missing and stays recorded
/// and protected, nothing is settled, and nothing is issued.
#[test]
fn a_missing_directory_settles_only_what_absence_settles() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let operation = left_registering(&engine, &fx, &codec, &specification);
    let directory = fx.scratch.path.join("native").join(format!("op-{operation}"));
    std::fs::remove_dir_all(&directory).unwrap();
    let seen = recovered(&engine, &fx, 2, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert!(matches!(seen.registration, Settlement::Committed { .. }), "{seen:?}");
    assert_eq!(seen.end.split(':').next(), Some("unresolved"), "{seen:?}");
    assert!(seen.conditions.contains(&Condition::PrivateDataMissing), "{seen:?}");
    assert_eq!(seen.issued, 0);
    let items = items(&fx, &operation);
    assert!(items[1].retained_slot.is_some(), "the retained original stays recorded: {items:?}");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// E2D-B2-WP3 §15 F3, §17 P: storage that does not answer is never taken
/// as absent. The recovered registration of records an actual execution
/// left `registering` commits (it reads no storage); its cleanup then admits
/// the authorized disposal of the superseded incumbent, finds the native
/// area's storage not answering when it reopens the operation directory,
/// and reverses the disposal's pre-issue withdrawal: nothing is issued, the
/// cleanup ends `unavailable` with [`Condition::Unavailable`], never
/// `PrivateDataMissing`, and the operation stays unsettled in `attention`
/// with the original retained, its kind recorded and its slot in place.
/// The same entry over the reachable area then disposes of it and settles.
#[test]
fn storage_that_does_not_answer_ends_the_cleanup_unavailable_never_absent() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let operation = left_registering(&engine, &fx, &codec, &specification);
    let retained = items(&fx, &operation)[1].retained_kind;
    let slot = items(&fx, &operation)[1].retained_slot.clone().unwrap();
    let kept = slot_path(&fx, &operation, &slot).join("set_webp_q90.7z");
    let unreachable = unreachable_scope(&fx);
    let seen = recovered_under(&engine, &fx, 2, &operation, generated(), unreachable).recv_timeout(WAIT).unwrap();
    assert!(matches!(seen.registration, Settlement::Committed { .. }), "{seen:?}");
    assert_eq!(seen.end.split(':').next(), Some("unavailable"), "{seen:?}");
    assert!(seen.conditions.iter().any(|c| matches!(c, Condition::Unavailable(_))), "{seen:?}");
    assert!(!seen.conditions.contains(&Condition::PrivateDataMissing), "{seen:?}");
    assert_eq!(seen.issued, 0, "nothing was issued");
    let capture = &items(&fx, &operation)[1];
    assert_eq!(capture.retained_kind, retained, "the withdrawal was reversed: {capture:?}");
    assert!(capture.retained_kind.is_some() && kept.exists());
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);

    let seen = recovered(&engine, &fx, 3, &operation, generated()).recv_timeout(WAIT).unwrap();
    assert_eq!(seen.settled, Some(("resolved", false)), "{seen:?}");
    assert!(!kept.exists());
    eventually("the job ended", || engine.summary().running == 0);
    released(&engine);
    assert!(engine.join().settled());
}

/// A recovery job that owns `operation` and hands it, with a protected
/// reservation of the request unit and no outcome capacity, to its
/// recovered registration (an entry as a recovery composition may make one
/// for an operation retaining no incumbent).
struct Entering {
    operation: OperationId,
    successor: Option<RecoveredSuccessor>,
    authority: Option<crate::jobs::Authority>,
    /// Where given, the entry is made as a recovery's share-bounded entry
    /// makes one (`Class::Entry`): its request unit and this execution
    /// structure from the protected share, and still no outcome capacity.
    structure: Option<Need>,
}

impl Continuation for Entering {
    fn kind(&self) -> &'static str {
        "archive_recovery"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => match execution.own(GENERATION, self.operation.as_str()) {
                Ok(owned) => {
                    self.authority = Some(owned.into_authority());
                    let mut needs = vec![(Resource::DatabaseRequests, Need::count(1))];
                    let class = match self.structure {
                        Some(structure) => {
                            needs.push((Resource::Structures, structure));
                            Class::Entry
                        }
                        None => Class::Protected,
                    };
                    Next::Await(self, Wait::Reserve { class, needs })
                }
                Err(refused) => Next::Done(Err(format!("{refused:?}"))),
            },
            Completion::Reserved(mut reservation) => {
                let (Some(authority), Some(successor)) = (self.authority.take(), self.successor.take()) else {
                    return Next::Done(Err("resumed twice".to_owned()));
                };
                let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return Next::Done(Err("no request unit".to_owned()));
                };
                // The rest, the execution structure where one was reserved,
                // is handed over as an entry's reservation is.
                let retained = if reservation.holds(Resource::Structures).is_zero() {
                    crate::jobs::Reservation::empty(Class::Protected)
                } else {
                    reservation
                };
                let recovering = crate::generated::registration::Recovering {
                    kind: &crate::archive::CREATE,
                    operation: self.operation.clone(),
                    authority,
                    request,
                    retained,
                    extent: None,
                    structure: None,
                };
                Next::Await(Box::new(Register::recovered(recovering, successor)), Wait::Yield)
            }
            other => Next::Done(Err(format!("resumed with {other:?}"))),
        }
    }
}

fn entry_engine(fx: &Staging7, execution_threads: usize, overrides: &[(Resource, Capacity)]) -> Arc<Engine> {
    let limits = staging_limits(execution_threads);
    let provisional = crate::jobs::capacities(&limits);
    let capacities = Capacities::new(Resource::ALL.map(|resource| {
        let capacity = overrides
            .iter()
            .find(|(overridden, _)| *overridden == resource)
            .map_or(provisional.get(resource), |(_, capacity)| *capacity);
        (resource, capacity)
    }));
    started(fx, Engine::with_capacities(limits, Arc::new(std::time::Instant::now), capacities).unwrap())
}

/// What a live cleanup reported, with the ownership it reported it under.
#[derive(Debug)]
struct Owned {
    seen: Seen,
    rounds: crate::generated::cleanup::Rounds,
    /// The paths and states of the outputs, in plan order.
    outputs: Vec<(String, OutputState)>,
    /// What the result's structural reservation held, and what its outputs'
    /// representation holds, measured with the shared allocation model.
    structure: Need,
    measured: u64,
    /// Execution structure, outcome and continuation capacity in use as it
    /// was reported.
    structures: Need,
    outcomes: Need,
    continuations: Need,
}

/// A report that keeps the result's structural reservation until it has
/// observed what it covers, as the D3 receiver will own it.
fn owning(sender: Sender<Owned>, ledger: Arc<Ledger>) -> Report {
    Box::new(move |execution, cleaned| {
        let measured = cleaned.outputs.as_ref().map_or(0, |outputs| {
            outputs.iter().fold(crate::specification::vec(outputs), |sum, output| {
                sum + crate::specification::string(&output.path)
                    + output.detail.as_ref().map_or(0, crate::specification::string)
            })
        });
        let owned = Owned {
            rounds: cleaned.rounds,
            outputs: cleaned
                .outputs
                .iter()
                .flatten()
                .map(|output| (output.path.clone(), output.state))
                .collect(),
            structure: cleaned
                .structure
                .as_ref()
                .map_or(Need::default(), |structure| structure.holds(Resource::Structures)),
            measured,
            structures: ledger.in_use(Resource::Structures),
            outcomes: ledger.in_use(Resource::Outcomes),
            continuations: ledger.in_use(Resource::Continuations),
            seen: Seen {
                kind: cleaned.kind.operation,
                end: format!("{}: {}", cleaned.end.name(), cleaned.end.detail()),
                settled: match cleaned.end {
                    End::Settled { outcome, replayed } => Some((outcome, replayed)),
                    _ => None,
                },
                issued: cleaned.issued,
                replayed: cleaned.replayed,
                conditions: cleaned.conditions,
                more: cleaned.more,
                registration: cleaned.registration,
                outputs: cleaned.outputs.map(|outputs| outputs.iter().map(|output| output.state).collect()),
                owned: execution.own(GENERATION, cleaned.operation.as_str()).is_err(),
            },
        };
        drop(cleaned.structure);
        sender.send(owned).unwrap();
        Ok(())
    })
}

/// Every unit and byte of `resource` free now, protected share included.
fn saturate(ledger: &Arc<Ledger>, resource: Resource) -> crate::jobs::Reservation {
    let total = ledger.capacities().get(resource).total;
    let used = ledger.in_use(resource);
    let free = Need::new(total.count - used.count, total.bytes - used.bytes);
    ledger.reserve(Class::Protected, &[(resource, free)]).unwrap()
}

/// The live registration's successor: it reports the outcome capacity and
/// the execution structure it was handed, makes every outcome unit of the
/// engine unavailable (held in `held` until the test drops it), so ordinary
/// admission is saturated and no protected capacity is left either, and
/// then continues with the live cleanup reporting to `report`. With
/// `closing`, every other resource is made unavailable the same way, the
/// execution structure's protected share included, and the engine's
/// admission closed (`Engine::drain`) before the cleanup begins.
fn saturated_live(
    ledger: &Arc<Ledger>,
    held: &Arc<std::sync::Mutex<Vec<crate::jobs::Reservation>>>,
    handed: Sender<(Need, Need)>,
    report: Report,
    closing: Option<Arc<Engine>>,
) -> crate::generated::registration::Successor {
    let (ledger, held) = (Arc::clone(ledger), Arc::clone(held));
    Box::new(move |registration| {
        let structure = registration.structure.holds(Resource::Structures);
        handed.send((registration.retained.holds(Resource::Outcomes), structure)).unwrap();
        let mut held = held.lock().unwrap();
        held.push(saturate(&ledger, Resource::Outcomes));
        if let Some(engine) = closing {
            for resource in Resource::ALL.into_iter().filter(|resource| *resource != Resource::Outcomes) {
                held.push(saturate(&ledger, resource));
            }
            engine.drain();
        }
        Box::new(Cleanup::live(registration, generated(), report))
    })
}

/// E2D-D2 §25 A, B, F, G: an actual execution that publishes two archives
/// to free destinations retains no incumbent, yet its cleanup still has a
/// directory to remove and a settlement to record. The registration-ready
/// state keeps one outcome for it (not zero), established before the first
/// command, so with every outcome unit of the engine then taken (ordinary
/// admission saturated, no protected capacity left) the cleanup asks for
/// nothing and settles. The execution structure reserved with the
/// settlement capacity is handed through the registration and the cleanup to
/// the result, where it covers the outputs' actual representation and is
/// still held, beside the job's continuation unit (the job is not terminal),
/// until the receiver drops it; once the job ends nothing is held.
///
/// D2-C1 F6: before the cleanup begins, every other resource is made
/// unavailable as well (specifications, continuations, database requests,
/// reads, codecs and both shares of the execution structure) and the
/// engine's admission is closed (`Engine::drain`): a new job is refused, and
/// the cleanup, which already owns its request unit, its outcome and its
/// structure, still needs no grant of any kind and settles.
#[test]
fn a_live_cleanup_retaining_no_incumbent_owns_its_settlement_and_structure() {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 1);
    let ledger = Arc::clone(engine.resources());
    let held = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (handed_tx, handed) = mpsc::channel();
    let (sender, owned) = mpsc::channel();
    let report = owning(sender, Arc::clone(&ledger));
    let successor = saturated_live(&ledger, &held, handed_tx, report, Some(Arc::clone(&engine)));
    let id = submit(&engine, &fx, &codec, 1, &create_specification(two_plans()), registering(successor), None);
    let (kept, structure) = handed.recv_timeout(WAIT).unwrap();
    assert_eq!(kept, retained(1), "one outcome kept although no incumbent is retained");
    assert!(structure.bytes > 0 && structure.count == 0, "{structure:?}");
    let owned = owned.recv_timeout(WAIT).expect("the cleanup needed no capacity while every resource was taken");
    assert!(
        engine.submit(9, "u", Work::Test(Box::new(|_| Ok(())))).is_err(),
        "admission is closed while the cleanup settles"
    );
    drop(std::mem::take(&mut *held.lock().unwrap()));
    wait_for(&engine, id, JobState::Succeeded);

    assert!(matches!(owned.seen.registration, Settlement::Committed { replayed: false, .. }), "{owned:?}");
    assert_eq!(owned.seen.settled, Some(("resolved", false)), "{owned:?}");
    assert_eq!(owned.seen.issued, 1, "the directory alone");
    assert_eq!(
        owned.outputs,
        [
            ("out/set_jpg_q80.cbz".to_owned(), OutputState::Published),
            ("set_webp_q90.7z".to_owned(), OutputState::Published)
        ]
    );
    assert_eq!(owned.structure, structure, "the structure handed on whole");
    assert!(owned.measured > 0 && owned.measured + crate::generated::cleanup::SUCCESSOR_BYTES <= owned.structure.bytes, "{owned:?}");
    assert_eq!(
        owned.structures,
        engine.resources().capacities().get(Resource::Structures).total,
        "still held as it was reported, beside the saturation: {owned:?}"
    );
    assert!(owned.continuations.count >= 1, "the job still held its unit: {owned:?}");
    assert!(!owned.seen.owned);
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    released(&engine);
    assert_eq!(engine.resources().in_use(Resource::Specifications), Need::default());
    assert!(engine.join().settled());
}

/// E2D-D2 §25 B (criterion 9): nothing was staged (one rendering failed, the
/// other destination is not authorized), so the execution is `Unbegun`: its
/// operation still `preparing`, with no item and its directory held. No
/// physical authority is made up for it: nothing is registered, and the live
/// cleanup, with the one outcome the execution kept and every other outcome
/// unit taken, clears the marker-bound preparation directory under its own
/// permit (the held handle closed first) and settles it `abandoned`. The
/// unauthorized destination is untouched, and every output is reported as
/// staging left it.
#[test]
fn a_live_execution_that_staged_nothing_clears_its_preparation() {
    let fx = Staging7::new();
    let _ = sources(&fx);
    fx.write("set_webp_q90.7z", b"not authorized");
    let codec = fx.codec("echo 'decoder exploded' >&2; exit 3", "cat", "");
    let engine = staging_engine(&fx, 1);
    let ledger = Arc::clone(engine.resources());
    let held = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (handed_tx, handed) = mpsc::channel();
    let (sender, owned) = mpsc::channel();
    let successor = saturated_live(&ledger, &held, handed_tx, owning(sender, Arc::clone(&ledger)), None);
    let id = submit(&engine, &fx, &codec, 1, &create_specification(two_plans()), registering(successor), None);
    let (kept, structure) = handed.recv_timeout(WAIT).unwrap();
    assert_eq!(kept, retained(1));
    assert!(structure.bytes > 0, "{structure:?}");
    let owned = owned.recv_timeout(WAIT).unwrap();
    assert_eq!(owned.structure, structure);
    drop(std::mem::take(&mut *held.lock().unwrap()));
    wait_for(&engine, id, JobState::Succeeded);

    assert_eq!(owned.seen.registration, Settlement::NotRequired);
    assert_eq!(owned.seen.settled, Some(("abandoned", false)), "{owned:?}");
    assert_eq!(owned.seen.issued, 1, "the preparation's clearing alone");
    assert_eq!(owned.seen.outputs, Some(vec![OutputState::NotPublished, OutputState::NotPublished]));
    assert_eq!(owned.rounds, crate::generated::cleanup::Rounds::default(), "no round delivered");
    assert!(owned.measured + crate::generated::cleanup::SUCCESSOR_BYTES <= owned.structure.bytes, "{owned:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), b"not authorized");
    assert!(receipts(&fx).is_empty());
    released(&engine);
    assert_eq!(engine.resources().in_use(Resource::Specifications), Need::default());
    assert!(engine.join().settled());
}

/// What [`live_further`] returns: the report, the write owner's attempts
/// when the live round was handed on, and the fixture with its operation.
struct Further {
    owned: Owned,
    attempts_at_handoff: u64,
    fx: Staging7,
    operation: String,
    calls: Vec<String>,
}

/// An actual execution that publishes one archive and replaces an incumbent;
/// its live round 1 commits. Under the job's ownership, before its cleanup,
/// the records are then given what an output established after its round was
/// fixed leaves (the test's statements): the published archive's item is no
/// member of a round and has no catalogue row, and the operation waits in
/// `attention`. Its live cleanup issues round 2 for it through the shared
/// registration. `lose` loses the confirmation of that write attempt (1 is
/// the first after the handoff); `injected` makes round 2's attempts fail.
fn live_further(lose: Option<u64>, injected: Option<crate::generated::registration::Injected>) -> Further {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let mut store = fx.store();
    if let Some(lose) = lose {
        let mut pattern = vec![false; lose as usize - 1];
        pattern.push(true);
        store.lose_confirmations(&pattern);
    }
    let engine = Engine::new(staging_limits(1)).unwrap();
    engine.start_writer_with(store).unwrap();
    let engine = Arc::new(engine);
    let ledger = Arc::clone(engine.resources());
    let (handed_tx, handed) = mpsc::channel();
    let (sender, owned) = mpsc::channel();
    let database = fx.scratch.path.join("app.db");
    let stats = Arc::clone(&engine);
    let successor: crate::generated::registration::Successor = Box::new(move |registration| {
        handed_tx.send(stats.writer_stats().unwrap().attempts).unwrap();
        let operation = registration.operation.id().as_str().to_owned();
        let db = rusqlite::Connection::open(&database).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        db.execute(
            "UPDATE native_operation_items SET registered_round = NULL
             WHERE operation_id = ?1 AND path = 'out/set_jpg_q80.cbz' AND effect = 'publish'",
            [&operation],
        )
        .unwrap();
        db.execute("DELETE FROM generated_artifacts WHERE relative_path = 'out/set_jpg_q80.cbz'", []).unwrap();
        db.execute("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1", [&operation]).unwrap();
        let cleanup = Cleanup::live(registration, generated(), owning(sender, ledger));
        Box::new(match injected {
            Some(injected) => cleanup.injecting_further(injected),
            None => cleanup,
        })
    });
    let id = submit(&engine, &fx, &codec, 1, &specification, registering(successor), None);
    let attempts_at_handoff = handed.recv_timeout(WAIT).unwrap();
    let owned = owned.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    eventually("every job ended", || engine.summary().running == 0);
    released(&engine);
    assert_eq!(engine.resources().in_use(Resource::Specifications), Need::default());
    let operation = fx.operation().as_str().to_owned();
    let calls = fx.calls();
    assert_eq!(calls, two_plan_calls(&members), "the staging's codec runs, once each");
    assert_eq!(read(&fx, "out/set_jpg_q80.cbz").unwrap(), container(&members[0]));
    assert_eq!(read(&fx, "set_webp_q90.7z").unwrap(), container(&members[1]));
    assert!(engine.join().settled());
    Further {
        owned,
        attempts_at_handoff,
        fx,
        operation,
        calls,
    }
}

/// E2D-D2 §25 C, D, F: a live cleanup's further registration round (see
/// [`live_further`]) is registered by the shared registration within the
/// same job, and the cleanup after it is the same live cleanup: the
/// execution's ordered outputs, the structural reservation, the counters and
/// the outcome capacity are carried, nothing rebuilt from the records, and
/// the job holds its unit until the result is reported. Round 2 registers
/// the archive once under its own permit; then, under round 1's receipt,
/// the superseded incumbent is disposed of and the directory removed, each
/// once, and the operation settles `resolved`: two rounds delivered and
/// committed.
///
/// With the confirmation of round 2's registration commit lost (the third
/// write after the handoff: the planning write that issued it, the write
/// establishing it, then its registration), the write owner attempts it
/// again and the receipt establishes it replayed: one receipt per round,
/// one catalogue row per archive, nothing physical repeated.
#[test]
fn a_further_live_round_keeps_the_live_result_and_replays_a_lost_confirmation() {
    let plain = live_further(None, None);
    let owned = &plain.owned;
    assert!(matches!(owned.seen.registration, Settlement::Committed { replayed: false, .. }), "{owned:?}");
    assert_eq!(owned.rounds, crate::generated::cleanup::Rounds { delivered: 2, committed: 2 });
    assert_eq!(owned.seen.settled, Some(("resolved", false)), "{owned:?}");
    assert_eq!(owned.seen.issued, 2, "the disposal and the directory, once each");
    assert_eq!(
        owned.outputs,
        [
            ("out/set_jpg_q80.cbz".to_owned(), OutputState::Published),
            ("set_webp_q90.7z".to_owned(), OutputState::Replaced)
        ],
        "the live outputs, carried in plan order across the round"
    );
    assert!(owned.structure.bytes > 0, "the execution structure, carried whole: {owned:?}");
    assert_eq!(owned.structures, owned.structure, "the job's own, held once as it was reported: {owned:?}");
    assert!(owned.continuations.count >= 1 && !owned.seen.owned);
    let rounds: Vec<u32> = receipts(&plain.fx).iter().map(|receipt| receipt.1).collect();
    assert_eq!(rounds, [1, 2]);
    assert_eq!(artifacts(&plain.fx).len(), 2);
    assert_eq!(plain.fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(plain.fx.native().is_empty());
    assert!(items(&plain.fx, &plain.operation).iter().all(|item| !item.pending && item.retained_slot.is_none()));

    let lost = live_further(Some(plain.attempts_at_handoff + 3), None);
    let owned = &lost.owned;
    assert!(matches!(owned.seen.registration, Settlement::Committed { replayed: true, .. }), "{owned:?}");
    assert_eq!(owned.rounds, crate::generated::cleanup::Rounds { delivered: 2, committed: 2 });
    assert_eq!(owned.seen.settled, Some(("resolved", false)), "{owned:?}");
    assert_eq!(owned.seen.issued, 2, "nothing issued again");
    assert_eq!(owned.outputs, plain.owned.outputs);
    let rounds: Vec<u32> = receipts(&lost.fx).iter().map(|receipt| receipt.1).collect();
    assert_eq!(rounds, [1, 2], "one receipt per round: no second permit");
    assert_eq!(artifacts(&lost.fx).len(), 2, "registered once");
    assert_eq!(lost.calls, plain.calls);
    assert_eq!(lost.fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
}

/// E2D-D2 §25 E: round 2's registration fails for a reason that persists.
/// That is an infrastructure failure of round 2 alone, never a refusal: no
/// refusal is recorded and round 2 stays `registering`, its archive
/// published and protected. Round 1's earlier success stands: its receipt
/// still authorizes its own members while round 2 is merely unresolved, so
/// the superseded incumbent is disposed of once; the operation stays
/// unsettled, its directory kept, and the live outputs are reported as the
/// execution left them.
#[test]
fn a_later_rounds_persistent_failure_keeps_the_earlier_success() {
    let failed = live_further(None, Some(Box::new(|_| Some(persistent()))));
    let owned = &failed.owned;
    assert!(matches!(owned.seen.registration, Settlement::Persistent { shared: false, .. }), "{owned:?}");
    assert_eq!(owned.rounds, crate::generated::cleanup::Rounds { delivered: 2, committed: 1 });
    assert!(owned.seen.end.starts_with("unresolved"), "{owned:?}");
    assert_eq!(owned.seen.issued, 1, "round 1's disposal alone");
    assert_eq!(
        owned.outputs,
        [
            ("out/set_jpg_q80.cbz".to_owned(), OutputState::Published),
            ("set_webp_q90.7z".to_owned(), OutputState::Replaced)
        ]
    );
    assert!(refusals(&failed.fx).is_empty(), "never a refusal");
    let rounds: Vec<u32> = receipts(&failed.fx).iter().map(|receipt| receipt.1).collect();
    assert_eq!(rounds, [1]);
    assert_eq!(failed.fx.operations(), [("registering".to_owned(), None)]);
    let items = items(&failed.fx, &failed.operation);
    let published = items.iter().find(|item| item.path == "out/set_jpg_q80.cbz").unwrap();
    assert!(published.pending && published.registered_round == Some(2), "{published:?}");
}

/// A live registration's successor that leaves the operation as it is: the
/// job ends, its ownership and reservations released, without a cleanup.
struct Leave;

impl Continuation for Leave {
    fn kind(&self) -> &'static str {
        "archive_left"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, _: Completion) -> Next {
        Next::Done(Ok(()))
    }
}

/// D2-C1 F3 and D2-RES03: an actual execution publishes two archives to free
/// destinations, retaining no incumbent, and its live round 1 commits; the
/// records are then given what [`live_further`] gives them (an archive
/// published after the round unregistered, the operation in `attention`),
/// and the job ends without a cleanup. The operation is entered as a
/// recovery's share-bounded entry makes an entry: its request unit and its
/// execution structure from the protected share (sized from the records'
/// extent, `registration::RECOVERED_STRUCTURE_BYTES`) and no outcome
/// capacity, which retaining nothing needs none of to establish its round.
/// That structure is the same for every operation (D2-HIST02).
/// Ordinary execution structure is all taken meanwhile, and independent
/// ordinary work still runs. The engine has one outcome unit, protected. The
/// cleanup reserves it, issues round 2 through the shared registration, and
/// the cleanup after the round uses the unit it carried rather than
/// reserving another (which could never be granted beside it): round 2
/// commits under its own permit, the directory is removed once, and the
/// operation settles `resolved`. The protected structure is carried whole
/// across the round into the result and released with it.
#[test]
fn a_recovered_entry_reuses_its_carried_unit_and_structure_across_a_further_round() {
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let specification = create_specification(two_plans());
    let engine = staging_engine(&fx, 1);
    let database = fx.scratch.path.join("app.db");
    let successor: crate::generated::registration::Successor = Box::new(move |registration| {
        let operation = registration.operation.id().as_str().to_owned();
        let db = rusqlite::Connection::open(&database).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        db.execute(
            "UPDATE native_operation_items SET registered_round = NULL
             WHERE operation_id = ?1 AND path = 'out/set_jpg_q80.cbz' AND effect = 'publish'",
            [&operation],
        )
        .unwrap();
        db.execute("DELETE FROM generated_artifacts WHERE relative_path = 'out/set_jpg_q80.cbz'", []).unwrap();
        db.execute("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1", [&operation]).unwrap();
        drop(registration);
        Box::new(Leave)
    });
    let id = submit(&engine, &fx, &codec, 1, &specification, registering(successor), None);
    wait_for(&engine, id, JobState::Succeeded);
    assert!(engine.join().settled());
    let operation = fx.operation();
    let extent = fx.store().extent(&operation).unwrap().unwrap();
    let structure = crate::generated::registration::needs(&extent)
        .into_iter()
        .find_map(|(resource, need)| (resource == Resource::Structures).then_some(need))
        .unwrap();
    assert_eq!(structure, Need::new(0, crate::generated::registration::RECOVERED_STRUCTURE_BYTES));

    let unit = Capacity {
        total: Need::new(1, crate::durable::RECORDED_ITEM_BYTES),
        protected: Need::new(1, crate::durable::RECORDED_ITEM_BYTES),
    };
    let engine = entry_engine(&fx, 2, &[(Resource::Outcomes, unit)]);
    let ledger = Arc::clone(engine.resources());
    let capacity = ledger.capacities().get(Resource::Structures);
    assert!(capacity.protected.bytes >= structure.bytes, "{capacity:?} {structure:?}");
    let ordinary = Need::new(0, capacity.total.bytes - capacity.protected.bytes);
    let taken = ledger.reserve(Class::Ordinary, &[(Resource::Structures, ordinary)]).unwrap();
    assert!(
        ledger.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, 1))]).is_err(),
        "no ordinary execution structure is left"
    );
    let (sender, owned) = mpsc::channel();
    let successor: RecoveredSuccessor = {
        let (scope, ledger) = (scope(&fx), Arc::clone(&ledger));
        Box::new(move |recovered| {
            Box::new(Cleanup::recovered(recovered, scope, 1 << 20, generated(), owning(sender, ledger)))
        })
    };
    let entry = Entering {
        operation: operation.clone(),
        successor: Some(successor),
        authority: None,
        structure: Some(structure),
    };
    engine.submit(2, "7", Work::Continuation(Box::new(entry))).unwrap();
    let unrelated = engine.submit(3, "u", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    wait_for(&engine, unrelated, JobState::Succeeded);
    let owned = owned
        .recv_timeout(WAIT)
        .expect("the cleanup after the round used the unit it carried");

    assert!(matches!(owned.seen.registration, Settlement::Committed { replayed: false, .. }), "{owned:?}");
    assert_eq!(owned.rounds, crate::generated::cleanup::Rounds { delivered: 1, committed: 1 });
    assert_eq!(owned.seen.settled, Some(("resolved", false)), "{owned:?}");
    assert_eq!(owned.seen.issued, 1, "the directory, once");
    assert_eq!(owned.structure, structure, "the protected structure, carried whole across the round");
    assert_eq!(
        owned.structures,
        Need::new(0, ordinary.bytes + structure.bytes),
        "held once as it was reported, beside the ordinary share taken: {owned:?}"
    );
    assert_eq!(owned.outcomes, Need::default(), "its one unit released before the result is reported");
    assert!(!owned.seen.owned);
    let rounds: Vec<u32> = receipts(&fx).iter().map(|receipt| receipt.1).collect();
    assert_eq!(rounds, [1, 2]);
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    eventually("the entered job ended", || engine.summary().running == 0);
    assert_eq!(ledger.in_use(Resource::Structures), ordinary, "the entry's structure released");
    drop(taken);
    released(&engine);
    assert!(engine.join().settled());
}

/// The live chain whose cleanup hands its complete result to the job's owned
/// result through the shared report (`generated::result::report`).
fn reported_chain() -> crate::generated::registration::Successor {
    Box::new(move |registration| Box::new(Cleanup::live(registration, generated(), crate::generated::result::report())))
}

/// The JSON items of one report page.
fn page_items(page: &crate::reports::Page) -> Vec<Value> {
    serde_json::from_slice::<Vec<Value>>(&page.items).unwrap()
}

/// The original registered identities reach the published
/// report's identities section through the actual connected chain: an
/// Archive execution registered by the write owner, its cleanup, the job's
/// retained owned result, the report's publication and `Section::Identities`,
/// with no stand-in successor. They are the REG-05 rows as committed: full
/// width, original ordinals and roles, never read again from the catalogue,
/// which is emptied after the registration and before the publication. Live
/// and with the registration's confirmation lost and replayed; the
/// publication's own replay answers with the same summary and page.
#[test]
fn registered_identities_reach_the_published_report_through_the_live_chain() {
    use crate::jobs::Published;
    use crate::persistence::Store;
    use crate::reports::{Cursor, Section};
    let before = writes_before_registration();
    for lose in [false, true] {
        let fx = Staging7::new();
        let inputs = sources(&fx);
        let members = two_plan_members(&inputs);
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
        catalogue(&fx, &specification);
        let id = submit_owning(&engine, &fx, &codec, 1, &specification, publishing(registering(reported_chain())));
        wait_for(&engine, id, JobState::Succeeded);
        let recorded: Vec<(u32, String, i64)> = {
            let conn = connection(&fx);
            let mut statement = conn
                .prepare("SELECT ordinal, role, entity_id FROM native_registration_identities ORDER BY ordinal, role")
                .unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(recorded.len(), 2, "lost {lose}: {recorded:?}");
        // The catalogue changes after the registration: the report never
        // reads it again.
        connection(&fx).execute("DELETE FROM generated_artifacts", []).unwrap();
        assert!(artifacts(&fx).is_empty());

        let (result, _) = engine.result_status(id).unwrap().expect("the job bears an owned result");
        let Ok(Published::Published(summary)) = engine.publish_report(id, result) else {
            panic!("lost {lose}: the owned result's report was not published");
        };
        assert_eq!((summary.identities, summary.identity_count), ("recorded", 2), "lost {lose}: {summary:?}");
        assert_eq!(summary.registered, Some(true), "lost {lose}");
        let (paged_summary, page) = engine.report_page(result, Section::Identities, Cursor::default()).unwrap();
        assert_eq!(paged_summary, summary);
        assert_eq!((page.total, page.next), (2, None));
        let delivered: Vec<(u32, String, i64)> = page_items(&page)
            .iter()
            .map(|item| {
                (
                    item["ordinal"].as_u64().unwrap() as u32,
                    item["role"].as_str().unwrap().to_owned(),
                    item["entity_id"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(delivered, recorded, "lost {lose}: the REG-05 rows as committed");
        println!("NBF-1 identities (lost {lose}): {}", String::from_utf8_lossy(&page.items));

        let Ok(Published::Replayed(replayed)) = engine.publish_report(id, result) else {
            panic!("lost {lose}: a second publication is not a replay");
        };
        assert_eq!(replayed, summary);
        let (_, again) = engine.report_page(result, Section::Identities, Cursor::default()).unwrap();
        assert_eq!(again.items, page.items);

        acknowledge(&engine, id);
        assert!(engine.join().settled());
    }
}

/// A condition the live cleanup kept reaches the published
/// report's diagnostics as its own meaningful text, its UTF-8 intact. The
/// replacement of an incumbent whose name is not ASCII is stopped once the
/// capture freed the destination, another entry takes the path, and the
/// cleanup's restoration is refused by that occupant (as in
/// [`a_restoration_never_replaces_an_occupant_and_a_free_one_restores_the_original`]);
/// the chain then hands its result to the job's owned result and the report
/// is published from it.
#[test]
fn a_kept_condition_reaches_the_published_report_diagnostics_losslessly() {
    use crate::jobs::Published;
    use crate::reports::{Cursor, Section};
    const NAME: &str = "sét_wébp_q90 ✓.7z";
    let fx = Staging7::new();
    let inputs = sources(&fx);
    let members = two_plan_members(&inputs);
    let codec = fx.codec("cat", "cat", &listing(&members[1]));
    let original = b"the archive CreatorCrate published".to_vec();
    let specification = create_specification(json!([replacing(&fx, NAME, &original)]));
    catalogue(&fx, &specification);
    let engine = staging_engine(&fx, 1);
    let destination = fx.project().join(NAME);
    let probe = Probe {
        decide: Some(Box::new(move || {
            if destination.exists() {
                return Flow::Continue;
            }
            std::fs::write(&destination, b"another entry").unwrap();
            Flow::Stop
        })),
        ..observing(|_, _, _| Action::Continue)
    };
    let registrar = registering(reported_chain());
    let successor: Successor = Box::new(move |staged: Staged| Box::new(staged.publication(registrar).probed(probe)));
    let id = submit_owning(&engine, &fx, &codec, 1, &specification, successor);
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(read(&fx, NAME).unwrap(), b"another entry", "the occupant is kept");

    let (result, _) = engine.result_status(id).unwrap().expect("the job bears an owned result");
    let Ok(Published::Published(summary)) = engine.publish_report(id, result) else {
        panic!("the owned result's report was not published");
    };
    assert!(summary.conditions >= 1, "{summary:?}");
    let mut texts = Vec::new();
    let mut cursor = Cursor::default();
    loop {
        let (_, page) = engine.report_page(result, Section::Diagnostics, cursor).unwrap();
        texts.extend(page_items(&page).into_iter().map(|item| item["text"].as_str().unwrap().to_owned()));
        match page.next {
            Some(next) => cursor = next,
            None => break,
        }
    }
    assert_eq!(texts.len(), summary.diagnostics, "{texts:?}");
    let condition = texts
        .iter()
        .find(|text| text.starts_with("condition: RestorationRefused"))
        .unwrap_or_else(|| panic!("no kept condition in the diagnostics: {texts:?}"));
    assert!(condition.contains("ordinal: 0"), "{condition}");
    assert!(condition.contains(&format!("path: {NAME:?}")), "the path, UTF-8 intact: {condition}");
    assert!(condition.contains("error: "), "{condition}");
    println!("NBF-1 condition diagnostic ({} bytes): {condition}", condition.len());

    acknowledge(&engine, id);
    assert!(engine.join().settled());
}
