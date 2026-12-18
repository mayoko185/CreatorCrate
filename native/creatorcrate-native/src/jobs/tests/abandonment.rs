//! NAA-RQ1-D01 to D04 at the engine: a gated job is abandoned only before
//! its execution is accepted at its gate, under the same lock that accepts
//! the authorizing page, and its abandonment returns what it held.

use super::*;
use std::sync::Barrier;

fn ended(engine: &Engine, id: u64) -> bool {
    !matches!(state(engine, id), JobState::Queued | JobState::Running)
}

/// Each unaccepted standing: a submitted shell still queued, a selected job
/// waiting before any declaration, and one whose specification is partly
/// received. Each settles as cancelled without running, late pages are
/// refused, a repetition changes nothing, and its grant, slot,
/// specification storage and unit return, so the same project's next job
/// runs.
#[test]
fn abandonment_ends_every_unaccepted_gated_job_and_returns_what_it_held() {
    let engine = engine(1, 16);
    let ran = Arc::new(Mutex::new(None));
    let first = engine.submit_gated(1, "p", recording(&ran)).unwrap().id;
    let shell = engine.submit_gated(2, "p", recording(&ran)).unwrap().id;
    let token = waiting_token(&engine, first);
    assert_eq!(state(&engine, shell), JobState::Queued, "behind the project's grant");

    let abandoned = engine.abandon(shell).unwrap();
    assert_eq!((abandoned.state, abandoned.gate), (JobState::Cancelled, None));

    let abandoned = engine.abandon(first).unwrap();
    assert!(abandoned.stop_requested);
    assert_eq!(engine.proceed(first, &token, None, 0, b"", true), Err(ProceedError::NotWaiting), "a late page");
    wait_for_state(&engine, first, JobState::Cancelled);
    assert_eq!(engine.status(first).unwrap().gate, Some(GateView::Closed));
    assert!(ran.lock().unwrap().is_none(), "nothing ran");
    for id in [first, shell] {
        let again = engine.abandon(id).unwrap();
        assert_eq!(again.state, JobState::Cancelled, "a repetition answers the standing");
    }

    // Incomplete assembly of a continuation's specification.
    let (steps_tx, steps) = mpsc::channel();
    let assembling = engine
        .submit_gated(
            3,
            "p",
            stepped(move |_, completion| {
                steps_tx.send(format!("{completion:?}")).unwrap();
                Ok(None)
            }),
        )
        .unwrap()
        .id;
    let token = waiting_token(&engine, assembling);
    let declared = Declared { bytes: 6, paths: 1 };
    engine.proceed(assembling, &token, Some(declared), 0, b"abc", false).unwrap();
    assert_ne!(engine.resources().in_use(Resource::Specifications), Need::default(), "its storage is held");
    assert_eq!(engine.abandon(assembling).unwrap().state, JobState::Cancelled);
    assert_eq!(engine.proceed(assembling, &token, None, 3, b"def", true), Err(ProceedError::NotWaiting));
    assert!(steps.try_recv().is_err(), "no step ran");
    assert_eq!(engine.resources().in_use(Resource::Specifications), Need::default());
    assert_eq!(engine.continuations(), (0, 0, 0, 0));
    assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());

    // The same project's grant serves its next job at once.
    let next = engine.submit_gated(4, "p", recording(&ran)).unwrap().id;
    let token = waiting_token(&engine, next);
    engine.proceed(next, &token, None, 0, b"", true).unwrap();
    wait_for_state(&engine, next, JobState::Succeeded);
    assert!(ran.lock().unwrap().take().is_some());

    // Not gated, or not known: refused, changing nothing.
    let (body, running) = gated();
    let ungated = engine.submit(5, "q", body).unwrap().id;
    running.wait_started();
    assert_eq!(engine.abandon(ungated), Err(AbandonRefused::Ungated));
    assert!(!engine.status(ungated).unwrap().stop_requested);
    running.finish(Ok(()));
    wait_for_state(&engine, ungated, JobState::Succeeded);
    assert_eq!(engine.abandon(99), Err(AbandonRefused::Unknown(UnknownJob { expired: false })));
    assert!(engine.join().settled());
}

/// Accepted execution is never abandoned: authorized but not yet started
/// (no slot free for its first step), accepted and waiting for resources,
/// running, or terminal. Each refusal changes nothing, and the job settles
/// from its execution.
#[test]
fn abandonment_never_ends_accepted_execution() {
    let engine = engine(1, 16);
    let holder = engine.resources().reserve(Class::Protected, &[(Resource::Outcomes, all_outcomes())]).unwrap();
    let (steps_tx, steps) = mpsc::channel();
    let id = engine
        .submit_gated(
            1,
            "p",
            stepped(move |_, completion| {
                let name = format!("{completion:?}");
                steps_tx.send(name.split('(').next().unwrap().to_owned()).unwrap();
                match completion {
                    Completion::Authorized(_) => Ok(Some(outcomes(1))),
                    _ => Ok(None),
                }
            }),
        )
        .unwrap()
        .id;
    let token = waiting_token(&engine, id);
    // The only slot is taken by another project's body, so the authorized
    // continuation cannot take its first step yet.
    let (body, busy) = gated();
    let other = engine.submit(2, "q", body).unwrap().id;
    busy.wait_started();
    engine.proceed(id, &token, None, 0, b"", true).unwrap();
    assert_eq!(engine.abandon(id), Err(AbandonRefused::Accepted), "accepted before its first step");
    assert!(steps.try_recv().is_err(), "no step has run");
    assert!(!engine.status(id).unwrap().stop_requested, "the refusal changed nothing");
    busy.finish(Ok(()));
    wait_for_state(&engine, other, JobState::Succeeded);
    assert_eq!(steps.recv_timeout(WAIT).unwrap(), "Authorized");
    eventually("it waits for its resources", || engine.shared.lock().reserving.contains(&id));
    assert_eq!(engine.abandon(id), Err(AbandonRefused::Accepted), "accepted, waiting for resources");
    drop(holder);
    assert_eq!(steps.recv_timeout(WAIT).unwrap(), "Reserved");
    wait_for_state(&engine, id, JobState::Succeeded);
    assert_eq!(engine.abandon(id), Err(AbandonRefused::Accepted), "terminal after execution");

    // A synchronous body: authorized, then running.
    let (body, running) = gated();
    let sync = engine.submit_gated(3, "p", body).unwrap().id;
    let token = waiting_token(&engine, sync);
    engine.proceed(sync, &token, None, 0, b"", true).unwrap();
    assert_eq!(engine.abandon(sync), Err(AbandonRefused::Accepted), "authorized, taken or not");
    running.wait_started();
    assert_eq!(engine.abandon(sync), Err(AbandonRefused::Accepted), "running");
    running.finish(Ok(()));
    wait_for_state(&engine, sync, JobState::Succeeded);
    assert!(engine.join().settled());
}

/// D03 by actual races, both kinds of gated work: the authorizing page and
/// the abandonment are started together; exactly one is accepted. Abandoned,
/// nothing runs and a late page is refused; authorized, the job executes and
/// settles from its execution.
#[test]
fn abandonment_and_authorization_exclude_each_other() {
    let engine = engine(2, 16);
    let (mut abandoned, mut authorized) = (0, 0);
    for n in 1..=300u64 {
        let ran = Arc::new(AtomicBool::new(false));
        let marked = Arc::clone(&ran);
        let job = if n % 2 == 0 {
            work(move |_| {
                marked.store(true, Ordering::SeqCst);
                Ok(())
            })
        } else {
            stepped(move |_, _| {
                marked.store(true, Ordering::SeqCst);
                Ok(None)
            })
        };
        let id = engine.submit_gated(n, "p", job).unwrap().id;
        let token = waiting_token(&engine, id);
        let barrier = Barrier::new(2);
        // Staggered by a varying few microseconds, alternately on either
        // side, so each order is reached and many fall near the boundary.
        let spins = (n % 32) * 200;
        let (page_spins, abandon_spins) = if n % 4 < 2 { (spins, 0) } else { (0, spins) };
        let spin = |count: u64| (0..count).for_each(|_| std::hint::spin_loop());
        let (page, abandonment) = thread::scope(|scope| {
            let page = scope.spawn(|| {
                barrier.wait();
                spin(page_spins);
                engine.proceed(id, &token, None, 0, b"", true)
            });
            let abandonment = scope.spawn(|| {
                barrier.wait();
                spin(abandon_spins);
                engine.abandon(id)
            });
            (page.join().unwrap(), abandonment.join().unwrap())
        });
        eventually("the job settles", || ended(&engine, id));
        match (page, abandonment) {
            (Err(ProceedError::NotWaiting), Ok(_)) => {
                abandoned += 1;
                assert_eq!(state(&engine, id), JobState::Cancelled);
                assert_eq!(engine.proceed(id, &token, None, 0, b"", true), Err(ProceedError::NotWaiting));
                assert!(!ran.load(Ordering::SeqCst), "abandoned work never runs");
            }
            (Ok(_), Err(AbandonRefused::Accepted)) => {
                authorized += 1;
                assert_eq!(state(&engine, id), JobState::Succeeded);
                assert!(ran.load(Ordering::SeqCst), "accepted work runs");
            }
            other => panic!("job {id}: both or neither accepted: {other:?}"),
        }
    }
    eprintln!("ABANDONMENT-RACE abandoned {abandoned} authorized {authorized}");
    assert_eq!(abandoned + authorized, 300);
    assert!(abandoned > 0 && authorized > 0, "both orders were raced");
    assert_eq!(engine.resources().in_use(Resource::Specifications), Need::default());
    assert!(engine.join().settled());
}

/// Under ordinary saturation (every slot taken, the waiting queue full)
/// abandonment needs nothing, and the slot its gated body held serves the
/// queued work at once.
#[test]
fn abandonment_needs_no_capacity_and_frees_what_it_held() {
    let engine = engine(1, 2);
    let ran = Arc::new(Mutex::new(None));
    let waiting = engine.submit_gated(1, "p", recording(&ran)).unwrap().id;
    waiting_token(&engine, waiting);
    let (body, queued) = gated();
    let other = engine.submit(2, "q", body).unwrap().id;
    let last = engine.submit(3, "r", work_ok()).unwrap().id;
    assert_eq!(engine.submit(4, "s", work_ok()), Err(AdmissionError::CapacityReached));
    thread::sleep(Duration::from_millis(30));
    assert!(!queued.has_started(), "the gated body holds the only slot");
    engine.abandon(waiting).unwrap();
    queued.wait_started();
    queued.finish(Ok(()));
    for id in [other, last] {
        wait_for_state(&engine, id, JobState::Succeeded);
    }
    wait_for_state(&engine, waiting, JobState::Cancelled);
    assert!(ran.lock().unwrap().is_none());
    assert!(engine.join().settled());
}

/// A result-bearing job abandoned at its gate keeps its complete result,
/// stating that it was cancelled and made nothing, until its owner passes
/// it on and it is released.
#[test]
fn an_abandoned_result_bearing_job_keeps_its_result_for_its_owner() {
    let engine = Engine::with_capacities(limits(1, 4), Arc::new(Instant::now), owned_capacities(4, 1)).unwrap();
    let id = engine.submit_result_bearing(1, "p", stepped(|_, _| Ok(None))).unwrap().id;
    waiting_token(&engine, id);
    engine.abandon(id).unwrap();
    wait_for_state(&engine, id, JobState::Cancelled);
    let (result, view) = engine.result_status(id).unwrap().unwrap();
    assert_eq!(view, OwnedView::Available);
    let reader = engine.read_result(id, result).unwrap();
    assert_eq!(reader.state(), &JobState::Cancelled);
    assert!(reader.payload().is_none(), "nothing physical is made up");
    drop(reader);
    assert_eq!(engine.result_slots_taken(), 1, "held until released");
    let mut passed = None;
    let (_, passing) = engine
        .release_passing(id, |held, _| {
            passed = Some(held);
            true
        })
        .unwrap();
    assert_eq!((passing, passed), (Passing::Passed, Some(result)));
    assert_eq!(engine.release_result(id, result, Released::Surrendered), Ok(Released::Surrendered));
    assert_eq!(engine.result_slots_taken(), 0);
    assert!(engine.join().settled());
}
