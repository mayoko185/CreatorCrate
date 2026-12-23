//! The registration of a recovered round (`Register::recovered`): durable
//! records an actual Archive operation left, real SQLite through the
//! session's write owner, and the same registration transaction, retry and
//! reconciliation as a live round. The records are left by the actual
//! resumable staging and physical execution whose live registration did not
//! commit (an injected failure of its registration transaction alone),
//! refused, or committed; a historical round in `attention` without a
//! refusal is left by the historical settlement (`settle_registration` with a
//! reported refusal, as the application's registration left such rounds). No
//! process restart takes place: the recovered work is a later job of the same
//! session that owns the operation and reserves its settlement capacity, as a
//! recovery composition does, and enters the registration with nothing of
//! the physical execution. Its successor here is a test boundary that reports
//! what it received and gives the operation up, as an isolated verification
//! ends at a durable boundary.

use super::*;
use crate::generated::registration::{
    Establishment, Ineligible, NotEntered, RECOVERED_AFTER_REGISTRATION, Reattempted, Recovered,
    RecoveredSuccessor, Recovering, Round, Shortfall,
};
use crate::jobs::{self, Observer, OwnershipRefused, Wait};
use crate::persistence::generated::{Authority, Reattempt};
use crate::persistence::registration::{Extent, RegistrationRequest, RoundStanding, Standings};

/// What the recovered registration's successor received.
#[derive(Debug)]
struct Got {
    kind: &'static str,
    operation: String,
    settlement: Settlement,
    round: Option<Round>,
    after: Phase,
    /// Whether the authority handed on still covers the operation, and the
    /// job the session's table holds it for (this job's own `own` refused).
    owned: (bool, Option<u64>),
    observed: bool,
    request: Need,
    retained: Need,
    establishment: Establishment,
    standings: Option<Standings>,
    /// `Recovered::standing` of the current round, where the records were
    /// read.
    current: Option<RoundStanding>,
    /// `Recovered::standing` of round 1.
    first: RoundStanding,
}

/// The successor: reports what it received, then gives the operation, its
/// ownership and the reservations up.
struct Boundary {
    recovered: Option<Recovered>,
    observer: Observer,
    sender: Sender<Got>,
}

impl Continuation for Boundary {
    fn kind(&self) -> &'static str {
        "archive_recovered"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        if !matches!(completion, Completion::Resumed) {
            return Next::Done(Err(format!("the boundary resumed with {completion:?}")));
        }
        let Some(recovered) = self.recovered.take() else {
            return Next::Done(Err("nothing was handed over".to_owned()));
        };
        let operation = recovered.operation.as_str().to_owned();
        let held = match execution.own(GENERATION, &operation) {
            Err(OwnershipRefused::Held { job, request: None }) => Some(job),
            _ => None,
        };
        let current = recovered.standings.as_ref().map(|read| recovered.standing(read.current));
        let got = Got {
            kind: recovered.kind.operation,
            current,
            first: recovered.standing(1),
            establishment: recovered.establishment,
            standings: recovered.standings,
            settlement: recovered.settlement,
            round: recovered.round,
            after: recovered.after_registration,
            owned: (recovered.authority.covers(GENERATION, &operation), held),
            observed: self.observer.owned_operations(GENERATION).contains(&operation),
            request: recovered.request.holds(Resource::DatabaseRequests),
            retained: recovered.retained.holds(Resource::Outcomes),
            operation,
        };
        drop((recovered.authority, recovered.request, recovered.retained));
        self.sender.send(got).unwrap();
        Next::Done(Ok(()))
    }
}

/// The recovered work entering the registration: it takes the operation's
/// ownership and the settlement capacity of its retained incumbents, then
/// hands both, and nothing else, to the registration.
struct Entry {
    operation: OperationId,
    /// The operation the job takes the ownership of, `operation` unless a
    /// test hands the registration a foreign one.
    owned: OperationId,
    retained: usize,
    /// The bytes of the outcome capacity reserved, if not those of
    /// `retained` recorded items.
    outcome_bytes: Option<u64>,
    /// What the registration revalidates as sized.
    extent: Option<Extent>,
    authority: Option<jobs::Authority>,
    successor: Option<RecoveredSuccessor>,
    injected: Option<crate::generated::registration::Injected>,
    establishing: Option<crate::generated::registration::Injected>,
}

impl Continuation for Entry {
    fn kind(&self) -> &'static str {
        "archive_recovery"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => match execution.own(GENERATION, self.owned.as_str()) {
                Ok(owned) => {
                    self.authority = Some(owned.into_authority());
                    let mut needs = crate::durable::resumable::needs(self.retained);
                    if let Some(bytes) = self.outcome_bytes {
                        needs[1].1.bytes = bytes;
                    }
                    Next::Await(self, Wait::Reserve { class: Class::Protected, needs })
                }
                Err(refused) => Next::Done(Err(format!("{refused:?}"))),
            },
            Completion::Reserved(mut reservation) => {
                let (Some(authority), Some(successor)) = (self.authority.take(), self.successor.take()) else {
                    return Next::Done(Err("the entry was resumed twice".to_owned()));
                };
                let request = reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap();
                let recovering = Recovering {
                    kind: &crate::archive::CREATE,
                    operation: self.operation.clone(),
                    authority,
                    request,
                    retained: reservation,
                    extent: self.extent.take(),
                    structure: None,
                };
                let register = match (self.injected.take(), self.establishing.take()) {
                    (Some(injected), _) => Register::recovered_injecting(recovering, successor, injected),
                    (None, Some(injected)) => Register::recovered_establishing_injecting(recovering, successor, injected),
                    (None, None) => Register::recovered(recovering, successor),
                };
                Next::Await(Box::new(register), Wait::Yield)
            }
            other => Next::Done(Err(format!("the entry resumed with {other:?}"))),
        }
    }
}

/// Submits the recovered registration of `operation`, reserving `retained`
/// outcomes, and returns its job and what its successor receives.
fn recover(engine: &Engine, submission: u64, operation: &str, retained: usize) -> (u64, Receiver<Got>) {
    recover_as(engine, submission, operation, operation, retained, None)
}

fn recover_as(
    engine: &Engine,
    submission: u64,
    operation: &str,
    owned: &str,
    retained: usize,
    injected: Option<crate::generated::registration::Injected>,
) -> (u64, Receiver<Got>) {
    submit_entry(engine, submission, operation, |entry| {
        entry.owned = OperationId::parse(owned).unwrap();
        entry.retained = retained;
        entry.injected = injected;
    })
}

/// The successor of a recovered registration whose result `sender`
/// receives.
fn reporting(engine: &Engine, sender: Sender<Got>) -> RecoveredSuccessor {
    let observer = engine.observer();
    Box::new(move |recovered| {
        Box::new(Boundary {
            recovered: Some(recovered),
            observer,
            sender,
        })
    })
}

/// Submits an [`Entry`] for `operation`, as `adjust` makes it.
fn submit_entry(engine: &Engine, submission: u64, operation: &str, adjust: impl FnOnce(&mut Entry)) -> (u64, Receiver<Got>) {
    let (sender, received) = mpsc::channel();
    let mut entry = Entry {
        operation: OperationId::parse(operation).unwrap(),
        owned: OperationId::parse(operation).unwrap(),
        retained: 0,
        outcome_bytes: None,
        extent: None,
        authority: None,
        successor: Some(reporting(engine, sender)),
        injected: None,
        establishing: None,
    };
    adjust(&mut entry);
    let id = engine.submit(submission, "7", Work::Continuation(Box::new(entry))).unwrap().id;
    (id, received)
}

/// Executes `specification` whose live registration fails for a reason that
/// persists: its round stays `registering` in the records, every member
/// protected. Returns what the live registration handed on.
fn left_registering(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
) -> super::Received {
    let (sender, received) = mpsc::channel();
    let failing = Register::injecting(boundary(sender), Box::new(|_| Some(persistent())));
    let id = submit(engine, fx, codec, submission, specification, failing, None);
    let failed = received.recv_timeout(WAIT).unwrap();
    wait_for(engine, id, JobState::Succeeded);
    assert!(matches!(failed.settlement, Settlement::Persistent { shared: false, .. }), "{:?}", failed.settlement);
    failed
}

/// The round the records hold for `operation`: its request; its members
/// and retained captures stay in the records (D2-HIST02).
fn expected_round(request: &RegistrationRequest, reattempted: Reattempted) -> Round {
    Round {
        request: request.clone(),
        reattempted,
    }
}

/// How many members the round of `request` has and how many captures the
/// operation retains, as the item records say.
fn round_records(fx: &Staging7, request: &RegistrationRequest) -> (usize, usize) {
    let items = items(fx, request.operation_id.as_str());
    let members = items.iter().filter(|item| item.registered_round == Some(request.round)).count();
    let retained = items
        .iter()
        .filter(|item| item.effect == Effect::Capture && matches!(item.state, ItemState::Applied | ItemState::Uncertain))
        .count();
    (members, retained)
}

fn writer_attempts(engine: &Engine) -> u64 {
    engine.writer_stats().unwrap().attempts
}

/// E2D-B1 §14 1, 6: a round the records left `registering` (REG-01) is
/// established from the records under the recovered job's ownership and
/// registered by the write owner through the shared transaction: both
/// catalogue rows, the receipt under the round's own permit and the round's
/// settlement to `attention`, once. Nothing physical takes part: no codec
/// run, no call and no change to the published files, the protected members
/// or the retained incumbent. The successor receives the round, the members
/// and the retained capture the records hold, the job's ownership still
/// held, the request unit and the retained capacity; the existing recovery
/// then completes the cleanup from the receipt alone.
#[test]
fn an_unresolved_round_is_registered_from_its_records_and_handed_on_owned() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    catalogue(&fx, &specification);
    let catalogued = artifacts(&fx);
    let engine = staging_engine(&fx, 2);
    let failed = left_registering(&engine, &fx, &codec, 1, &specification);
    let request = round(&failed).clone();
    assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
    assert_eq!(artifacts(&fx), catalogued, "nothing registered live");
    let (calls, published, protected) = (fx.calls(), files(&fx.project()), states(&fx, &failed.operation));

    let (id, got) = recover(&engine, 2, &failed.operation, 1);
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(
        got.settlement,
        Settlement::Committed {
            reply: crate::persistence::generated::committed_reply(2, 2),
            replayed: false
        }
    );
    assert_eq!(round_records(&fx, &request), (3, 1));
    assert_eq!(got.round, Some(expected_round(&request, Reattempted::No)));
    assert_eq!((got.kind, got.after), ("archive_create", RECOVERED_AFTER_REGISTRATION));
    assert_eq!(got.operation, failed.operation);
    assert_eq!(got.owned, (true, Some(id)), "the ownership reaches the successor held by the job");
    assert!(got.observed);
    assert_eq!((got.request, got.retained), (Need::count(1), retained(1)));

    assert_eq!(receipts(&fx), [(failed.operation.clone(), 1, request.permit_token.clone())]);
    assert!(refusals(&fx).is_empty());
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    let (cbz, sevenz) = (container(&members[0]), container(&members[1]));
    let registered = artifacts(&fx);
    assert_eq!(registered.len(), 2);
    assert!(registered.iter().any(|row| row.1 == "out/set_jpg_q80.cbz" && row.2 == sha256(&cbz)));
    assert!(registered.iter().any(|row| row.0 == catalogued[0].0 && row.2 == sha256(&sevenz)));
    assert_eq!(fx.calls(), calls, "no codec run again");
    assert_eq!(files(&fx.project()), published, "nothing physical again");
    assert_eq!(states(&fx, &failed.operation), protected, "every member still protected");

    let check = recovery_check(&fx, &engine, 3);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(artifacts(&fx), registered, "settled from the receipt, nothing registered again");
    assert_eq!(receipts(&fx).len(), 1);
    assert!(engine.join().settled());
}

/// E2D-B1 §14 2 (REG-03): a historical round waiting in `attention` with
/// neither a receipt nor a recorded refusal is found eligible in the write
/// owner's transaction, requested again there under the same round, members
/// and permit, and registered through the same transaction: once, with
/// nothing physical repeated and no refusal recorded.
#[test]
fn an_unconfirmed_historical_round_is_requested_again_and_registered() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let failed = left_registering(&engine, &fx, &codec, 1, &specification);
    let request = round(&failed).clone();
    let id = OperationId::parse(&failed.operation).unwrap();
    // The historical settlement of a reported refusal records none.
    let historical = fx.store().settle_registration(&id, request.round, Phase::Attention, true).unwrap();
    assert_eq!(historical, crate::persistence::registration::RoundSettlement::Uncommitted);
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert!(refusals(&fx).is_empty());
    assert_eq!(
        fx.store().write(|w| w.reattempt_standing(&id)).unwrap(),
        Reattempt::Eligible(request.clone())
    );
    let (calls, published, protected) = (fx.calls(), files(&fx.project()), states(&fx, &failed.operation));

    let (job, got) = recover(&engine, 2, &failed.operation, 1);
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", got.settlement);
    assert_eq!(got.round, Some(expected_round(&request, Reattempted::Confirmed)));
    assert_eq!(receipts(&fx), [(failed.operation.clone(), 1, request.permit_token.clone())]);
    assert!(refusals(&fx).is_empty());
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!((fx.calls(), files(&fx.project())), (calls, published));
    assert_eq!(states(&fx, &failed.operation), protected);
    assert!(engine.join().settled());
}

/// E2D-B1 §14 3: a round whose refusal is recorded (REG-02) is handed on as
/// refused, with its recorded reason, by the one write that established it:
/// it is not requested again, its refusal and protection stay as they are,
/// and recovering it again does the same and nothing more.
#[test]
fn a_recorded_refusal_is_handed_on_and_never_requested_again() {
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
    let refused = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let Settlement::Refused { reason, replayed: false } = &refused.settlement else {
        panic!("{:?}", refused.settlement);
    };
    let recorded = refusals(&fx);
    let (rows, protected) = (artifacts(&fx), states(&fx, &refused.operation));

    for submission in [2, 3] {
        let before = writer_attempts(&engine);
        let (job, got) = recover(&engine, submission, &refused.operation, 1);
        let got = got.recv_timeout(WAIT).unwrap();
        wait_for(&engine, job, JobState::Succeeded);
        assert_eq!(
            got.settlement,
            Settlement::Refused {
                reason: reason.clone(),
                replayed: true
            }
        );
        assert_eq!(got.round, None, "no round was established to register");
        assert_eq!(writer_attempts(&engine) - before, 1, "one write established it; nothing was attempted again");
        assert_eq!(refusals(&fx), recorded);
        assert!(receipts(&fx).is_empty());
        assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
        assert_eq!(artifacts(&fx), rows);
        assert_eq!(states(&fx, &refused.operation), protected);
    }
    assert!(engine.join().settled());
}

/// E2D-B1 §14 4, 6: a round whose receipt is committed is recognized from
/// the receipt and handed on as committed, replayed: no catalogue row is
/// written again and the operation is not moved. A registration handed an
/// ownership of another operation is refused before anything is attempted.
#[test]
fn a_committed_round_is_recognized_and_nothing_is_registered_again() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (id, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    let committed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let Settlement::Committed { reply, replayed: false } = &committed.settlement else {
        panic!("{:?}", committed.settlement);
    };
    let (rows, protected) = (artifacts(&fx), states(&fx, &committed.operation));
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);

    let (job, got) = recover(&engine, 2, &committed.operation, 1);
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert_eq!(
        got.settlement,
        Settlement::Committed {
            reply: reply.clone(),
            replayed: true
        }
    );
    assert_eq!(artifacts(&fx), rows);
    assert_eq!(receipts(&fx).len(), 1);
    assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
    assert_eq!(states(&fx, &committed.operation), protected);

    let other = "0123456789abcdef0123456789abcdef";
    let before = writer_attempts(&engine);
    let (job, got) = recover_as(&engine, 3, &committed.operation, other, 1, None);
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(
        matches!(got.settlement, Settlement::Unauthorized { authority: Authority::Operation, .. }),
        "{:?}",
        got.settlement
    );
    assert_eq!(writer_attempts(&engine), before, "nothing attempted");
    assert!(engine.join().settled());
}

/// E2D-B1 §14 5 (E2C2-C1-R1 M1): a receipt and a refusal recorded for the
/// same round, whether the operation moved on from the receipt or is still
/// `registering`, contradict each other. The registration hands that on,
/// neither registered nor refused, and changes nothing: the records, the
/// members' protection and the retained incumbent stay as they are.
#[test]
fn contradictory_authority_is_handed_on_and_changes_nothing() {
    for registering in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let engine = staging_engine(&fx, 2);
        let (operation, request) = if registering {
            let failed = left_registering(&engine, &fx, &codec, 1, &specification);
            let request = round(&failed).clone();
            (failed.operation, request)
        } else {
            let (id, received) = registered(&engine, &fx, &codec, 1, &specification, None);
            let committed = received.recv_timeout(WAIT).unwrap();
            wait_for(&engine, id, JobState::Succeeded);
            let request = round(&committed).clone();
            (committed.operation, request)
        };
        connection(&fx)
            .execute(
                "INSERT INTO native_registration_refusals
                     (operation_id, registration_round, permit_token, reason, refused_at)
                 VALUES (?1, ?2, ?3, 'contradicting', 0)",
                rusqlite::params![operation, request.round, request.permit_token],
            )
            .unwrap();
        let before = (
            fx.operations(),
            items(&fx, &operation),
            artifacts(&fx),
            receipts(&fx),
            refusals(&fx),
            files(&fx.scratch.path.join("native")),
        );

        let (job, got) = recover(&engine, 2, &operation, 1);
        let got = got.recv_timeout(WAIT).unwrap();
        wait_for(&engine, job, JobState::Succeeded);
        let Settlement::Contradicted(why) = &got.settlement else {
            panic!("registering: {registering}: {:?}", got.settlement);
        };
        let expected = if registering { "refusal is still recorded" } else { "both a receipt and a recorded refusal" };
        assert!(why.contains(expected), "{why}");
        assert_eq!(got.round, None);
        let after = (
            fx.operations(),
            items(&fx, &operation),
            artifacts(&fx),
            receipts(&fx),
            refusals(&fx),
            files(&fx.scratch.path.join("native")),
        );
        assert!(after == before, "registering: {registering}: the records or the retained data changed");
        assert!(engine.join().settled());
    }
}

/// E2D-B1 §14 7 (REG-01): another connection holds the database's write lock
/// (real SQLite contention) when the recovered round is to be established,
/// and the engine's only execution worker is free. The registration waits
/// for the write owner without the worker: unrelated work takes the only
/// worker and completes meanwhile, and nothing is registered. Once the lock is
/// released, the write owner's next attempt goes on by itself, with no new
/// admission, recovery check or client, and the round commits once; nothing
/// physical is repeated. (Each of the registration's bounded steps between
/// its writes needs a worker, as a live registration's do; none is held
/// while a write waits.)
#[test]
fn a_recovered_registration_waits_out_real_contention_without_a_worker() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 1);
    let failed = left_registering(&engine, &fx, &codec, 1, &specification);
    let (calls, published) = (fx.calls(), files(&fx.project()));

    let holder = connection(&fx);
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (job, got) = recover(&engine, 2, &failed.operation, 1);
    eventually("the recovered registration never waited", || {
        matches!(engine.status(job).unwrap().write, Some(WriteView::Deferred { reason: "contention", .. }))
    });
    let (release, released) = mpsc::channel::<()>();
    let other = engine
        .submit(
            3,
            "other",
            Work::Test(Box::new(move |_| {
                let _ = released.recv_timeout(WAIT);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    wait_for(&engine, other, JobState::Running);
    release.send(()).unwrap();
    wait_for(&engine, other, JobState::Succeeded);
    assert!(
        matches!(engine.status(job).unwrap().write, Some(WriteView::Deferred { reason: "contention", .. })),
        "the registration still waits for its write, holding no worker"
    );
    assert!(receipts(&fx).is_empty(), "nothing registered while the lock is held");
    assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    eventually("the round was never registered", || receipts(&fx).len() == 1);
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", got.settlement);
    assert!(engine.writer_stats().unwrap().deferred >= 1);
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!((fx.calls(), files(&fx.project())), (calls, published), "nothing physical again");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert!(engine.join().settled());
}

/// E2D-B1 §11, REG-04: one recovered round's registration fails for a reason
/// that persists (injected into its transaction alone). Its result says so,
/// operation-local, with the round the records established, never refused;
/// its round stays `registering` and protected. Another operation's recovered
/// round is registered next by the same write owner, and a later recovery of
/// the first, whose failure does not recur, registers it once.
#[test]
fn an_operation_local_failure_of_one_recovered_round_holds_up_no_other() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 2);
    let first = create_specification(json!([two_plans()[0].clone()]));
    let mut other = two_plans()[0].clone();
    other["path"] = json!("out/other.cbz");
    let second = create_specification(json!([other]));
    let a = left_registering(&engine, &fx, &codec, 1, &first);
    let b = left_registering(&engine, &fx, &codec, 2, &second);
    let calls = fx.calls();

    let injected: crate::generated::registration::Injected = Box::new(|_| Some(persistent()));
    let (job, got) = recover_as(&engine, 3, &a.operation, &a.operation, 0, Some(injected));
    let failed = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    let Settlement::Persistent {
        failure: Some(Failure::Persistent),
        shared: false,
        ..
    } = &failed.settlement
    else {
        panic!("{:?}", failed.settlement);
    };
    assert_eq!(failed.round, Some(expected_round(round(&a), Reattempted::No)));
    assert_eq!(states(&fx, &a.operation), [(Effect::Publish, ItemState::Applied, true)]);

    let (job, got) = recover(&engine, 4, &b.operation, 0);
    let registered = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(matches!(registered.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", registered.settlement);
    assert_eq!(fx.operations(), [("registering".to_owned(), None), ("attention".to_owned(), None)]);

    let (job, got) = recover(&engine, 5, &a.operation, 0);
    let again = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(matches!(again.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", again.settlement);
    assert_eq!(receipts(&fx).len(), 2);
    assert_eq!(artifacts(&fx).len(), 2);
    assert_eq!(fx.calls(), calls, "no codec run again");
    assert!(engine.join().settled());
}

/// An engine with its write owner on the fixture's database, whose resource
/// capacities are the provisional ones but for `overrides`.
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

/// An engine whose write owner's first commit applies and has its
/// confirmation lost (the test store's hook), as a commit that reports an
/// I/O failure may have applied.
fn losing_engine(fx: &Staging7, execution_threads: usize) -> Arc<Engine> {
    let mut store = fx.store();
    store.lose_confirmations(&[true]);
    let engine = Engine::new(staging_limits(execution_threads)).unwrap();
    engine.start_writer_with(store).unwrap();
    Arc::new(engine)
}

/// What a recovery job reports of its protected entries.
type Entered = Vec<Result<u64, NotEntered>>;

/// A synchronous recovery job of project "7" that enters the recovered
/// registration of each of `operations` as `kind`
/// (`generated::registration::enter`), each with its successor, reports what
/// each entry returned, and then keeps its project grant until `hold` says,
/// if given.
fn entering(
    fx: &Staging7,
    kind: &'static crate::generated::Kind,
    entries: Vec<(String, RecoveredSuccessor)>,
    results: Sender<Entered>,
    hold: Option<Receiver<()>>,
) -> Work {
    let database = fx.scratch.path.join("app.db");
    Work::Test(Box::new(move |execution| {
        let store = crate::persistence::Store::open_expecting(&database, GENERATION).map_err(|e| e.to_string())?;
        let entered = entries
            .into_iter()
            .map(|(operation, successor)| {
                let operation = OperationId::parse(&operation).unwrap();
                crate::generated::registration::enter(execution, &store, kind, &operation, successor)
            })
            .collect();
        results.send(entered).unwrap();
        if let Some(hold) = hold {
            let _ = hold.recv_timeout(WAIT);
        }
        store.close().map_err(|e| e.to_string())
    }))
}

/// Runs one recovery job entering each of `operations` as `kind` and returns
/// what each entry returned and what each entered registration's successor
/// received, once the job has settled.
fn enter_all(
    engine: &Engine,
    fx: &Staging7,
    submission: u64,
    kind: &'static crate::generated::Kind,
    operations: &[&str],
) -> (Entered, Vec<Receiver<Got>>) {
    let mut receivers = Vec::new();
    let entries = operations
        .iter()
        .map(|operation| {
            let (sender, received) = mpsc::channel();
            receivers.push(received);
            (operation.to_string(), reporting(engine, sender))
        })
        .collect();
    let (results, entered) = mpsc::channel();
    let job = engine.submit(submission, "7", entering(fx, kind, entries, results, None)).unwrap().id;
    let entered = entered.recv_timeout(WAIT).unwrap();
    wait_for(engine, job, JobState::Succeeded);
    (entered, receivers)
}

/// Holds a started-continuation unit while it waits for a codec unit, then
/// ends.
struct Occupying;

impl Continuation for Occupying {
    fn kind(&self) -> &'static str {
        "occupying"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => Next::Await(
                self,
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs: vec![(Resource::Codecs, Need::count(1))],
                },
            ),
            Completion::Reserved(_) => Next::Done(Ok(())),
            other => Next::Done(Err(format!("resumed with {other:?}"))),
        }
    }
}

/// Every resource a recovered entry reserves is given back, and no
/// operation is owned.
fn released(engine: &Engine) {
    for resource in [Resource::Continuations, Resource::DatabaseRequests, Resource::Outcomes] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
    }
    assert!(engine.observer().owned_operations(GENERATION).is_empty());
}

/// E2D-B2-WP1 §8, §9, §11 A, B, F, H, J (actual protected entry): a
/// synchronous recovery job of project "7" takes the ownership of an
/// operation whose round the records left `registering`, sizes it from the
/// records, reserves protected capacity and enters its registration as a job
/// of its own, while the only ordinary started-continuation unit is held by a
/// waiting continuation and a later ordinary continuation job stays queued.
/// The entered job is not admitted through the queue and holds no project
/// grant: it registers the round through the write owner's shared
/// transaction (successful authoritative replay of B1's two-transaction
/// sequence) while the recovery job still runs holding project "7"'s grant
/// (deliberately kept here to show that no same-project grant is needed).
/// Its successor receives the exact ownership, held by the entered job, the
/// round, the complete standing and the reservations; afterwards every
/// ownership and reservation is released.
#[test]
fn a_protected_entry_registers_beside_occupied_ordinary_capacity_and_the_project_grant() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    // One ordinary and one protected started-continuation unit.
    let engine = entry_engine(&fx, 2, &[(Resource::Continuations, Capacity::counted(2, 1))]);
    let failed = left_registering(&engine, &fx, &codec, 1, &specification);
    let request = round(&failed).clone();
    let (calls, published) = (fx.calls(), files(&fx.project()));

    let codec_unit = engine
        .resources()
        .reserve(Class::Ordinary, &[(Resource::Codecs, Need::count(1))])
        .unwrap();
    let occupying = engine.submit(2, "other", Work::Continuation(Box::new(Occupying))).unwrap().id;
    eventually("the ordinary unit was never taken", || {
        engine.resources().in_use(Resource::Continuations) == Need::count(1)
    });
    let queued = engine.submit(3, "third", Work::Continuation(Box::new(Occupying))).unwrap().id;

    let (sender, got) = mpsc::channel();
    let (results, entered) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let entries = vec![(failed.operation.clone(), reporting(&engine, sender))];
    let parent = engine
        .submit(4, "7", entering(&fx, &crate::archive::CREATE, entries, results, Some(hold)))
        .unwrap()
        .id;
    let entered = entered.recv_timeout(WAIT).unwrap();
    let [Ok(child)] = entered.as_slice() else {
        panic!("{entered:?}");
    };
    let got = got.recv_timeout(WAIT).unwrap();
    assert_eq!(engine.status(parent).unwrap().state, JobState::Running, "project 7's grant is still held");
    assert_eq!(engine.status(queued).unwrap().state, JobState::Queued, "ordinary capacity stayed occupied");
    let child = wait_for(&engine, *child, JobState::Succeeded);
    assert_eq!((child.kind, child.project.as_str()), ("archive_create", "7"));

    assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", got.settlement);
    assert_eq!(got.round, Some(expected_round(&request, Reattempted::No)));
    assert_eq!(got.establishment, Establishment::Committed);
    assert_eq!((got.current.clone(), got.first.clone()), (Some(RoundStanding::Committed), RoundStanding::Committed));
    assert_eq!(got.standings.as_ref().map(|read| read.current), Some(request.round));
    assert_eq!(got.owned, (true, Some(child.id)), "the entered job owns the operation");
    assert_eq!((got.request, got.retained), (Need::count(1), retained(1)));
    assert_eq!(receipts(&fx), [(failed.operation.clone(), 1, request.permit_token.clone())]);
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert_eq!((fx.calls(), files(&fx.project())), (calls, published), "nothing physical again");

    release.send(()).unwrap();
    wait_for(&engine, parent, JobState::Succeeded);
    drop(codec_unit);
    wait_for(&engine, occupying, JobState::Succeeded);
    wait_for(&engine, queued, JobState::Succeeded);
    released(&engine);
    assert!(engine.join().settled());
}

/// E2D-B2-WP1 §6, §11 C (E2D-B1 F1, F2): the write establishing a historical
/// round commits its request again, and its confirmation is lost (the test
/// store's hook: committed, then reported as an I/O failure). It is never
/// taken as uncommitted. Attempted again by the write owner, it reads the
/// round `registering`: the sizing under the job's ownership read it in
/// `attention`, so the request again is confirmed, and the round registers
/// once. Where the attempt again fails persistently (injected), the records
/// are read again requesting nothing and establish the same (reconciled).
/// Where that reading fails too, the establishment stays uncertain: no
/// registration is attempted and the round stays as the records hold it.
#[test]
fn a_lost_establishing_confirmation_is_settled_only_by_the_records() {
    for (variant, failing) in [("lost", 0..0), ("reconciled", 2..3), ("uncertain", 2..4)] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (specification, _) = plans_with_incumbent(&fx);
        let (operation, request) = {
            let engine = staging_engine(&fx, 2);
            let failed = left_registering(&engine, &fx, &codec, 1, &specification);
            assert!(engine.join().settled());
            (failed.operation.clone(), round(&failed).clone())
        };
        let id = OperationId::parse(&operation).unwrap();
        fx.store().settle_registration(&id, request.round, Phase::Attention, true).unwrap();
        let extent = fx.store().extent(&id).unwrap().unwrap();
        assert_eq!((extent.phase.as_str(), extent.retained), ("attention", 1));

        let engine = losing_engine(&fx, 2);
        let injected: crate::generated::registration::Injected =
            Box::new(move |attempt| failing.contains(&attempt).then(persistent));
        let (job, got) = submit_entry(&engine, 1, &operation, |entry| {
            entry.retained = 1;
            entry.extent = Some(extent);
            entry.establishing = Some(injected);
        });
        let got = got.recv_timeout(WAIT).unwrap();
        wait_for(&engine, job, JobState::Succeeded);
        if variant == "uncertain" {
            let Settlement::Uncertain { shared: false, detail, .. } = &got.settlement else {
                panic!("{variant}: {:?}", got.settlement);
            };
            assert!(detail.contains("no registration was attempted"), "{detail}");
            assert_eq!((got.establishment, got.round.as_ref()), (Establishment::Uncertain, None));
            assert_eq!(got.first, RoundStanding::Uncertain);
            assert!(receipts(&fx).is_empty(), "nothing registered");
            assert_eq!(fx.operations(), [("registering".to_owned(), None)], "the request again stands");
        } else {
            assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{variant}: {:?}", got.settlement);
            let establishment = if variant == "lost" { Establishment::Committed } else { Establishment::Reconciled };
            assert_eq!(got.establishment, establishment, "{variant}");
            assert_eq!(got.round, Some(expected_round(&request, Reattempted::Confirmed)), "{variant}");
            assert_eq!(receipts(&fx), [(operation.clone(), 1, request.permit_token.clone())]);
            assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
            assert_eq!(artifacts(&fx).len(), 2);
        }
        assert!(refusals(&fx).is_empty());
        assert!(engine.writer_stats().unwrap().deferred >= 1, "{variant}: the lost confirmation was waited out");
        assert!(engine.join().settled());
    }
}

/// E2D-B2-WP1 §7, §11 D, G (E2D-B1 F5, F6): a recovered obligation whose
/// retained incumbent needs outcome capacity that is in use is deferred at
/// its entry, naming the resource, before its ownership is transferred or
/// anything is written; the same recovery job first enters an independent
/// obligation, which takes the one outcome left free (an obligation
/// retaining nothing still needs one for its cleanup, E2D-B2-WP2 §10) and
/// registers meanwhile. One that needs
/// more than protected capacity could ever give is unreservable. A
/// registration handed too few outcome bytes for what the records need is
/// handed on as unreserved, typed, its round's request again never issued.
/// Then the deferred obligation enters and registers. Nothing is refused as
/// a business decision or treated as lost authority.
#[test]
fn capacity_shortfalls_change_nothing_and_hold_up_no_independent_obligation() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 2);
    let (specification, _) = plans_with_incumbent(&fx);
    let a = left_registering(&engine, &fx, &codec, 1, &specification);
    let mut other = two_plans()[0].clone();
    other["path"] = json!("out/other.cbz");
    let b = left_registering(&engine, &fx, &codec, 2, &create_specification(json!([other])));
    let a_id = OperationId::parse(&a.operation).unwrap();
    fx.store().settle_registration(&a_id, round(&a).round, Phase::Attention, true).unwrap();
    let needed = retained(1);

    let outcomes = engine.resources().capacities().get(Resource::Outcomes).total;
    let all_but_one = Need::new(outcomes.count - 1, outcomes.bytes - crate::durable::RECORDED_ITEM_BYTES);
    let held = engine.resources().reserve(Class::Protected, &[(Resource::Outcomes, all_but_one)]).unwrap();
    let (entered, receivers) = enter_all(&engine, &fx, 3, &crate::archive::CREATE, &[&b.operation, &a.operation]);
    let [Ok(_), Err(NotEntered::Deferred(shortfall))] = entered.as_slice() else {
        panic!("{entered:?}");
    };
    assert_eq!(*shortfall, Shortfall { resource: Resource::Outcomes, needed, held: Need::default() });
    let registered = receivers[0].recv_timeout(WAIT).unwrap();
    assert!(matches!(registered.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", registered.settlement);
    assert_eq!(fx.operations(), [("attention".to_owned(), None), ("attention".to_owned(), None)]);
    assert_eq!(receipts(&fx).len(), 1, "only the independent obligation registered");
    drop(held);
    eventually("the entered job never settled", || engine.resources().in_use(Resource::Continuations) == Need::default());
    released(&engine);

    let small = Capacity {
        total: Need::new(1, crate::durable::RECORDED_ITEM_BYTES - 1),
        protected: Need::new(1, crate::durable::RECORDED_ITEM_BYTES - 1),
    };
    let narrow = entry_engine(&fx, 1, &[(Resource::Outcomes, small)]);
    let (entered, _) = enter_all(&narrow, &fx, 1, &crate::archive::CREATE, &[&a.operation]);
    let [Err(NotEntered::Unreservable(shortfall))] = entered.as_slice() else {
        panic!("{entered:?}");
    };
    assert_eq!((shortfall.resource, shortfall.needed), (Resource::Outcomes, needed));
    released(&narrow);
    assert!(narrow.join().settled());

    let extent = fx.store().extent(&a_id).unwrap();
    let (job, got) = submit_entry(&engine, 4, &a.operation, |entry| {
        entry.retained = 1;
        entry.outcome_bytes = Some(crate::durable::RECORDED_ITEM_BYTES - 1);
        entry.extent = extent;
    });
    let got = got.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert_eq!(
        got.settlement,
        Settlement::Unreserved(Shortfall {
            resource: Resource::Outcomes,
            needed,
            held: Need::new(1, crate::durable::RECORDED_ITEM_BYTES - 1),
        })
    );
    assert_eq!((got.round.as_ref(), got.owned), (None, (true, Some(job))), "handed on owned, not lost");
    assert_eq!(fx.operations()[0], ("attention".to_owned(), None), "the request again was never issued");

    let (entered, receivers) = enter_all(&engine, &fx, 5, &crate::archive::CREATE, &[&a.operation]);
    assert!(matches!(entered.as_slice(), [Ok(_)]), "{entered:?}");
    let got = receivers[0].recv_timeout(WAIT).unwrap();
    assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", got.settlement);
    assert_eq!(got.round.map(|round| round.reattempted), Some(Reattempted::Confirmed));
    assert_eq!(receipts(&fx).len(), 2);
    eventually("the entered job never settled", || engine.resources().in_use(Resource::Continuations) == Need::default());
    released(&engine);
    assert!(engine.join().settled());
}

/// D2-HIST03: the retained captures counted when an obligation was sized
/// under the job's ownership are counted again in the establishing
/// transaction. Where the records hold more or fewer, something other than
/// the owning job changed them: a contradiction, with the round neither
/// requested nor registered and the operation handed on still owned. Sized
/// as the records stand, the same round registers.
#[test]
fn a_retained_count_that_changed_since_it_was_sized_registers_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 2);
    let (specification, _) = plans_with_incumbent(&fx);
    let left = left_registering(&engine, &fx, &codec, 1, &specification);
    let id = OperationId::parse(&left.operation).unwrap();
    let sized = fx.store().extent(&id).unwrap().unwrap();
    assert_eq!(sized.retained, 1);
    let recover_sized = |submission: u64, retained: usize| {
        let (job, got) = submit_entry(&engine, submission, &left.operation, |entry| {
            entry.retained = 1;
            entry.extent = Some(Extent { retained, ..sized.clone() });
        });
        let got = got.recv_timeout(WAIT).unwrap();
        wait_for(&engine, job, JobState::Succeeded);
        assert_eq!(got.owned, (true, Some(job)));
        got
    };
    for (submission, retained) in [(2, 0), (3, 2)] {
        let got = recover_sized(submission, retained);
        let Settlement::Contradicted(why) = &got.settlement else {
            panic!("{:?}", got.settlement);
        };
        assert!(why.contains(&format!("{retained} retained")) && why.contains("1 retained"), "{why}");
        assert_eq!((got.round, receipts(&fx).len()), (None, 0));
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
    }
    let got = recover_sized(4, 1);
    assert!(matches!(got.settlement, Settlement::Committed { replayed: false, .. }), "{:?}", got.settlement);
    released(&engine);
    assert!(engine.join().settled());
}

/// E2D-B2-WP1 §5, §11 E (E2D-B1 F4, E2C2-C1-R1 M1): the complete standing of
/// an operation's rounds, read from real SQLite records an actual Archive
/// execution left and then changed by statements (constructed evidence). A
/// receipt is the standing of a committed round only beside no refusal and
/// under its permit; an earlier committed round keeps authorizing its own
/// members while a later round is unresolved, and loses that authority as
/// soon as contradicting evidence exists; evidence of a round never issued
/// contradicts the whole operation. Historical, refused, closed and
/// another generation's rounds keep their own standings.
#[test]
fn the_complete_standing_never_takes_a_receipt_alone_for_authority() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (job, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    let committed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(engine.join().settled());
    let first = round(&committed).clone();
    let operation = committed.operation.clone();
    let id = OperationId::parse(&operation).unwrap();
    let read = || fx.store().standings(&id).unwrap();
    let contradicted = |standing: RoundStanding| matches!(standing, RoundStanding::Contradicted(_));
    assert_eq!((read().current, read().of(1)), (1, RoundStanding::Committed));
    assert!(read().committed(1));
    assert_eq!(fx.store().write(|w| w.standings(&id)).unwrap(), read());

    let db = connection(&fx);
    let run = |sql: &str, permit: &str| {
        db.execute(sql, rusqlite::params![operation, permit]).unwrap();
    };
    let second = "ab".repeat(16);
    run(
        "UPDATE native_operations SET phase = 'registering', registration_round = 2, permit_token = ?2
         WHERE operation_id = ?1",
        &second,
    );
    assert_eq!((read().of(1), read().of(2)), (RoundStanding::Committed, RoundStanding::Registering));
    assert!(read().committed(1) && !read().committed(2), "the earlier round keeps its own authority");

    let refuse = "INSERT INTO native_registration_refusals
         (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, 1, ?2, 'contradicting', 0)";
    run(refuse, &first.permit_token);
    assert!(contradicted(read().of(1)) && !read().committed(1), "a receipt beside a refusal is not authority");
    assert!(read().contradiction().is_some());
    run("DELETE FROM native_registration_refusals WHERE operation_id = ?1 AND permit_token = ?2", &first.permit_token);
    run(
        "INSERT INTO native_registration_receipts
             (operation_id, registration_round, permit_token, reply, committed_at) VALUES (?1, 3, ?2, '{}', 1)",
        &second,
    );
    assert!(contradicted(read().of(1)) && contradicted(read().of(2)) && !read().committed(1));
    run("DELETE FROM native_registration_receipts WHERE operation_id = ?1 AND permit_token = ?2", &second);

    run("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1 AND permit_token = ?2", &second);
    assert_eq!(read().of(2), RoundStanding::Unconfirmed);
    run(
        "INSERT INTO native_registration_refusals
             (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, 2, ?2, 'refused', 0)",
        &second,
    );
    assert_eq!(read().of(2), RoundStanding::Refused);
    run("UPDATE native_operations SET phase = 'registering' WHERE operation_id = ?1 AND permit_token = ?2", &second);
    assert!(contradicted(read().of(2)), "a refusal still recorded while registering");
    run("DELETE FROM native_registration_refusals WHERE operation_id = ?1 AND permit_token = ?2", &second);
    run(
        "UPDATE native_operations SET phase = 'cleanup', permit_token = ?2 WHERE operation_id = ?1",
        crate::persistence::registration::CLOSED_PERMIT,
    );
    assert_eq!((read().of(1), read().of(2)), (RoundStanding::Committed, RoundStanding::Closed));
    assert!(read().committed(1));
    run("UPDATE native_operations SET generation = ?2 WHERE operation_id = ?1", &"0".repeat(32));
    assert!(matches!(read().of(1), RoundStanding::Unauthorized { authority: Authority::Operation, .. }));
    assert!(!read().committed(1));
}

/// E2D-B2-WP2 §5 (WP1-R1 N1): the one cleanup-eligibility reading
/// (`Standings::authority`) of an actual committed round 1 beside a later
/// round, changed by statements. While round 2 is merely unresolved
/// (registering, or uncertain after this session's registration), round 1
/// keeps authorizing its own members. A contradiction anywhere, or a
/// registration of round 2 found contradicted or unauthorized, withholds
/// round 1's authority too: a refusal of round 2 under another permit, a
/// receipt of round 2 under another permit. A current round the records
/// cannot hold (beyond the operation's item count) is refused as a
/// contradiction before anything is sized from it.
#[test]
fn an_earlier_receipt_never_authorizes_beside_a_contradiction_anywhere() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (job, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    let committed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(engine.join().settled());
    let operation = committed.operation.clone();
    let id = OperationId::parse(&operation).unwrap();
    let read = || fx.store().standings(&id).unwrap();
    let contradicted = |standing: RoundStanding| matches!(standing, RoundStanding::Contradicted(_));
    let db = connection(&fx);
    let run = |sql: &str, permit: &str| {
        db.execute(sql, rusqlite::params![operation, permit]).unwrap();
    };
    let (second, other) = ("ab".repeat(16), "cd".repeat(16));
    run(
        "UPDATE native_operations SET phase = 'registering', registration_round = 2, permit_token = ?2
         WHERE operation_id = ?1",
        &second,
    );
    assert_eq!(read().authority(1), RoundStanding::Committed);
    assert!(read().committed(1) && !read().committed(2));
    assert!(read().with_current(RoundStanding::Uncertain).committed(1), "an uncertain later round");
    let withheld = read().with_current(RoundStanding::Contradicted("met by the registration".to_owned()));
    assert!(contradicted(withheld.authority(1)) && !withheld.committed(1));
    let unauthorized = read().with_current(RoundStanding::Unauthorized {
        authority: Authority::Generation,
        reason: "retired".to_owned(),
    });
    assert!(!unauthorized.committed(1) && unauthorized.unauthorized().is_some());

    let refuse = "INSERT INTO native_registration_refusals
         (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, 2, ?2, 'wrong permit', 0)";
    run(refuse, &other);
    assert!(contradicted(read().authority(2)), "a refusal under another permit");
    assert!(contradicted(read().authority(1)) && !read().committed(1), "withholds the earlier round too");
    assert_eq!(read().of(1), RoundStanding::Committed, "round 1's own evidence is unchanged");
    run("DELETE FROM native_registration_refusals WHERE operation_id = ?1 AND permit_token = ?2", &other);
    run(
        "INSERT INTO native_registration_receipts
             (operation_id, registration_round, permit_token, reply, committed_at) VALUES (?1, 2, ?2, '{}', 1)",
        &other,
    );
    assert!(contradicted(read().authority(1)) && !read().committed(1), "a receipt under another permit");
    run("DELETE FROM native_registration_receipts WHERE operation_id = ?1 AND permit_token = ?2", &other);
    assert!(read().committed(1));

    run(
        "UPDATE native_operations SET registration_round = 4000000000 WHERE operation_id = ?1 AND permit_token = ?2",
        &second,
    );
    let impossible = read();
    assert!(impossible.contradiction().is_some_and(|why| why.contains("4000000000")), "{impossible:?}");
    assert!(contradicted(impossible.authority(1)) && !impossible.committed(1));
}

/// E2D-B2-WP3 §5 (WP2-R1 F1): an earlier result of the session never widens
/// standings read from the records. On an actual committed round 1, changed
/// by statements: a refusal recorded beside its receipt contradicts the
/// current round, and neither a committed, refused nor unconfirmed session
/// result replaces that contradiction, whether the standings were read
/// before the session's registration (`with_current`) or after it
/// (`restricted_by`). Read after it, a session result that is not committed
/// beside a round the records hold committed contradicts them; an uncertain
/// one leaves it committed. A round the records hold `registering` or
/// unconfirmed is never raised to committed by a committed session result,
/// and an uncertain one makes it uncertain, so it is not taken as refused.
#[test]
fn an_earlier_session_result_never_widens_the_records_standings() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let (job, received) = registered(&engine, &fx, &codec, 1, &specification, None);
    let committed = received.recv_timeout(WAIT).unwrap();
    wait_for(&engine, job, JobState::Succeeded);
    assert!(engine.join().settled());
    let operation = committed.operation.clone();
    let id = OperationId::parse(&operation).unwrap();
    let read = || fx.store().standings(&id).unwrap();
    let contradicted = |standing: RoundStanding| matches!(standing, RoundStanding::Contradicted(_));
    let db = connection(&fx);
    let run = |sql: &str, permit: &str| {
        db.execute(sql, rusqlite::params![operation, permit]).unwrap();
    };
    let first = receipts(&fx)[0].2.clone();
    let sessions = [RoundStanding::Committed, RoundStanding::Refused, RoundStanding::Unconfirmed];

    run(
        "INSERT INTO native_registration_refusals
             (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, 1, ?2, 'inserted', 0)",
        &first,
    );
    assert!(contradicted(read().of(1)));
    for session in &sessions {
        let before = read().with_current(session.clone());
        let after = read().restricted_by(1, session.clone());
        for standings in [&before, &after] {
            assert!(contradicted(standings.of(1)), "{session:?}: {standings:?}");
            assert!(!standings.committed(1) && standings.contradiction().is_some(), "{session:?}");
        }
    }
    run("DELETE FROM native_registration_refusals WHERE operation_id = ?1 AND permit_token = ?2", &first);

    assert!(read().restricted_by(1, RoundStanding::Committed).committed(1));
    assert!(read().restricted_by(1, RoundStanding::Uncertain).committed(1), "the records hold the commit");
    for session in [RoundStanding::Refused, RoundStanding::Unconfirmed] {
        let after = read().restricted_by(1, session.clone());
        assert!(contradicted(after.of(1)) && !after.committed(1), "{session:?}: {after:?}");
    }

    let second = "ab".repeat(16);
    run(
        "UPDATE native_operations SET phase = 'registering', registration_round = 2, permit_token = ?2
         WHERE operation_id = ?1",
        &second,
    );
    let raised = read().restricted_by(2, RoundStanding::Committed);
    assert_eq!(raised.of(2), RoundStanding::Registering, "never raised to committed");
    assert!(!raised.committed(2) && raised.committed(1));
    assert_eq!(read().restricted_by(2, RoundStanding::Uncertain).of(2), RoundStanding::Uncertain);
    run("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1 AND permit_token = ?2", &second);
    assert_eq!(read().restricted_by(2, RoundStanding::Committed).of(2), RoundStanding::Unconfirmed);
    let uncertain = read().restricted_by(2, RoundStanding::Uncertain);
    assert_eq!(uncertain.authority(2), RoundStanding::Uncertain, "not taken as refused");
    assert!(uncertain.committed(1), "the earlier committed round keeps its own members");
}

/// E2D-B2-WP1 §9, §11 I (E2D-B1 F7): what an entry finds about an operation
/// is told apart: an operation the records do not hold and one of another
/// kind are ineligible, one another job owns is skipped at once, and one of
/// another database generation is unauthorized; none is entered, and each
/// leaves the records and the ownership table as they were. An owned
/// operation with no round issued, and one whose round is closed, are
/// entered: their successor receives the ownership with no round and the
/// typed ineligibility, never an authority failure, since their cleanup may
/// still be required. (The round-0 and closed records are constructed by
/// statements from an actual execution's.)
#[test]
fn ineligible_operations_are_told_apart_from_unauthorized_ones() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, _) = plans_with_incumbent(&fx);
    let engine = staging_engine(&fx, 2);
    let failed = left_registering(&engine, &fx, &codec, 1, &specification);
    let operation = failed.operation.clone();
    let missing = "0123456789abcdef0123456789abcdef";
    let before = (fx.operations(), items(&fx, &operation));

    let (owning, owned) = mpsc::channel();
    let (release, hold) = mpsc::channel::<()>();
    let held = operation.clone();
    let holder = engine
        .submit(
            2,
            "holder",
            Work::Test(Box::new(move |execution| {
                let _owned = execution.own(GENERATION, &held).map_err(|e| format!("{e:?}"))?;
                owning.send(()).unwrap();
                let _ = hold.recv_timeout(WAIT);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    owned.recv_timeout(WAIT).unwrap();
    let (entered, _) = enter_all(&engine, &fx, 3, &crate::archive::CREATE, &[missing, &operation]);
    let [Err(NotEntered::Ineligible(Ineligible::Missing)), Err(NotEntered::Owned { job })] = entered.as_slice() else {
        panic!("{entered:?}");
    };
    assert_eq!(*job, holder);
    release.send(()).unwrap();
    wait_for(&engine, holder, JobState::Succeeded);

    let (entered, _) = enter_all(&engine, &fx, 4, &crate::watermark::production::CREATE, &[&operation]);
    let [Err(NotEntered::Ineligible(Ineligible::WrongKind { label }))] = entered.as_slice() else {
        panic!("{entered:?}");
    };
    assert_eq!(label, "Archive");
    let db = connection(&fx);
    let generation: String = db
        .query_row("SELECT generation FROM native_operations WHERE operation_id = ?1", [&operation], |row| row.get(0))
        .unwrap();
    let set_generation = |value: &str| {
        db.execute("UPDATE native_operations SET generation = ?2 WHERE operation_id = ?1", rusqlite::params![operation, value])
            .unwrap();
    };
    set_generation(&"0".repeat(32));
    let (entered, _) = enter_all(&engine, &fx, 5, &crate::archive::CREATE, &[&operation]);
    assert!(
        matches!(entered.as_slice(), [Err(NotEntered::Unauthorized { authority: Authority::Operation, .. })]),
        "{entered:?}"
    );
    set_generation(&generation);
    assert_eq!((fx.operations(), items(&fx, &operation)), before, "nothing changed");
    released(&engine);

    let mut submission = 6;
    for (sql, expected) in [
        (
            "UPDATE native_operation_items SET registered_round = NULL WHERE operation_id = ?1;
             UPDATE native_operations SET phase = 'attention', registration_round = 0, permit_token = NULL
             WHERE operation_id = ?1;",
            Ineligible::NoRound,
        ),
        (
            "UPDATE native_operations SET phase = 'cleanup', registration_round = 1, permit_token = ?2
             WHERE operation_id = ?1;",
            Ineligible::Closed,
        ),
    ] {
        let statements = sql.replace("?1", &format!("'{operation}'")).replace(
            "?2",
            &format!("'{}'", crate::persistence::registration::CLOSED_PERMIT),
        );
        db.execute_batch(&statements).unwrap();
        let constructed = fx.operations();
        let (entered, receivers) = enter_all(&engine, &fx, submission, &crate::archive::CREATE, &[&operation]);
        submission += 1;
        let [Ok(child)] = entered.as_slice() else {
            panic!("{entered:?}");
        };
        let got = receivers[0].recv_timeout(WAIT).unwrap();
        assert_eq!(got.settlement, Settlement::Ineligible(expected.clone()));
        assert_eq!((got.round.as_ref(), got.owned), (None, (true, Some(*child))), "{expected:?}");
        assert_eq!(got.establishment, Establishment::Committed);
        if expected == Ineligible::Closed {
            assert_eq!(got.first, RoundStanding::Closed);
        }
        assert_eq!(fx.operations(), constructed, "{expected:?}: nothing changed");
        eventually("the entered job never settled", || engine.resources().in_use(Resource::Continuations) == Need::default());
        released(&engine);
    }
    assert!(engine.join().settled());
}
