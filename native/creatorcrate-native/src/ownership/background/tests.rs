//! The schedule over a simulated session and clock and over a real one, and
//! single runs.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;

use super::super::tests::{Fixture, marker_text, token};
use super::*;
use crate::jobs::Limits;
use crate::persistence::tests::GENERATION;
use serde_json::json;

fn session(fx: &Fixture) -> Session {
    Session { engine: Arc::downgrade(&fx.engine), composition: Arc::clone(&fx.composition) }
}

fn finished(session: &mut Session, job: u64) -> Ran {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(ran) = session.ended(job) {
            return ran;
        }
        assert!(Instant::now() < deadline, "the run never ends");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Does one run of `of`; how it ended.
pub(in crate::ownership) fn run(fx: &Fixture, of: Lifecycle, first: bool) -> String {
    run_on(&fx.engine, &fx.composition, of, first)
}

/// Likewise on any engine that nothing else uses.
pub(crate) fn run_on(engine: &Arc<Engine>, composition: &Arc<Composition>, of: Lifecycle, first: bool) -> String {
    let ran = ran_on(engine, composition, of, first);
    for resource in [Resource::Structures, Resource::DatabaseRequests, Resource::Continuations] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    ran
}

/// Likewise beside other work.
pub(crate) fn ran_on(engine: &Arc<Engine>, composition: &Arc<Composition>, of: Lifecycle, first: bool) -> String {
    let mut session = Session { engine: Arc::downgrade(engine), composition: Arc::clone(composition) };
    let job = session.enter(GENERATION, of, first).unwrap();
    match finished(&mut session, job) {
        Ran::Whole { again: false } => "whole",
        Ran::Whole { again: true } => "whole, again",
        Ran::Deferred => "deferred",
        Ran::Stopped => "stopped",
        Ran::Failed => "failed",
    }
    .to_owned()
}

/// The schedule of a real session, its pauses passed by hand.
pub(crate) struct Driven {
    schedule: Schedule<Session>,
    skew: Duration,
}

impl Driven {
    pub(crate) fn new(engine: &Arc<Engine>, composition: &Arc<Composition>) -> Driven {
        let session = Session { engine: Arc::downgrade(engine), composition: Arc::clone(composition) };
        Driven { schedule: Schedule::new(session, Instant::now()), skew: Duration::ZERO }
    }

    pub(crate) fn turn(&mut self) -> bool {
        self.schedule.turn(Instant::now() + self.skew).is_some()
    }

    pub(crate) fn until(&mut self, what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !check() {
            assert!(Instant::now() < deadline, "never: {what}");
            assert!(self.turn(), "ended before: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub(crate) fn later(&mut self, time: Duration) {
        self.skew += time;
    }
}

const ADOPTION: Lifecycle = Lifecycle::Adoption;
const CLEANUP: Lifecycle = Lifecycle::Cleanup;

// ─── A simulated session ───────────────────────────────────────────

#[derive(Default)]
struct Told {
    generation: Option<String>,
    entered: Vec<(Lifecycle, bool)>,
    /// How the run under way ends, once it is said to.
    ends: Option<Ran>,
    refuses: Option<BackgroundRefused>,
    lines: usize,
}

struct Simulated(Rc<RefCell<Told>>);

impl Host for Simulated {
    fn generation(&self) -> Option<String> {
        self.0.borrow().generation.clone()
    }
    fn enter(&mut self, generation: &str, of: Lifecycle, first: bool) -> Result<u64, BackgroundRefused> {
        let mut told = self.0.borrow_mut();
        assert_eq!(Some(generation), told.generation.as_deref());
        if let Some(refused) = told.refuses {
            return Err(refused);
        }
        told.entered.push((of, first));
        Ok(told.entered.len() as u64)
    }
    fn ended(&mut self, job: u64) -> Option<Ran> {
        let mut told = self.0.borrow_mut();
        assert_eq!(job, told.entered.len() as u64, "only one is under way");
        told.ends.take()
    }
    fn tell(&mut self, _: &str) {
        self.0.borrow_mut().lines += 1;
    }
}

struct Clock {
    told: Rc<RefCell<Told>>,
    schedule: Schedule<Simulated>,
    now: Instant,
}

impl Clock {
    fn new() -> Clock {
        let told = Rc::new(RefCell::new(Told { generation: Some("a".to_owned()), ..Told::default() }));
        let now = Instant::now();
        Clock { schedule: Schedule::new(Simulated(Rc::clone(&told)), now), told, now }
    }

    fn entered(&self) -> Vec<(Lifecycle, bool)> {
        self.told.borrow().entered.clone()
    }

    /// How long after now the next run is entered, once the one under way
    /// ended as `ran`.
    fn next_after(&mut self, ran: Ran) -> Duration {
        self.told.borrow_mut().ends = Some(ran);
        let (from, count) = (self.now, self.entered().len());
        loop {
            let pause = self.schedule.turn(self.now).unwrap();
            assert!((TURN..=IDLE).contains(&pause), "{pause:?}");
            if self.entered().len() > count {
                return self.now - from;
            }
            self.now += pause;
        }
    }
}

#[test]
fn one_run_at_a_time_adoption_first_with_pauses_that_grow_and_are_capped() {
    let mut clock = Clock::new();
    clock.schedule.turn(clock.now);
    assert_eq!(clock.entered(), [(ADOPTION, true)]);
    // While it is under way nothing else is entered, however long.
    for _ in 0..200 {
        clock.now += IDLE;
        clock.schedule.turn(clock.now);
    }
    assert_eq!(clock.entered().len(), 1);
    assert_eq!(clock.next_after(Ran::Whole { again: true }), Duration::ZERO);
    assert_eq!(clock.entered()[1], (CLEANUP, true));
    // Adoption is due again a minute after it ended, cleanup later.
    let near = |found: Duration, seconds: u64| {
        let expected = Duration::from_secs(seconds);
        assert!(found >= expected && found <= expected + IDLE, "{found:?} is not {expected:?}");
    };
    near(clock.next_after(Ran::Whole { again: false }), 60);
    assert_eq!(clock.entered()[2], (ADOPTION, false));
    for expected in [120, 240, 480, 960, 1800, 1800, 1800] {
        let (mut waited, mut of) = (clock.next_after(Ran::Whole { again: true }), clock.entered().last().unwrap().0);
        if of == CLEANUP {
            waited += clock.next_after(Ran::Whole { again: false });
            of = clock.entered().last().unwrap().0;
        }
        assert_eq!(of, ADOPTION);
        near(waited, expected);
    }
}

#[test]
fn a_failure_is_told_once_and_tried_again_and_a_refusal_waits_shortly() {
    let mut clock = Clock::new();
    clock.schedule.turn(clock.now);
    assert_eq!(clock.next_after(Ran::Failed), Duration::ZERO, "cleanup is due");
    clock.next_after(Ran::Deferred);
    assert_eq!(clock.entered().last(), Some(&(ADOPTION, true)), "it is still the first");
    clock.next_after(Ran::Failed);
    assert_eq!(clock.told.borrow().lines, 1);
    let mut clock = Clock::new();
    clock.told.borrow_mut().refuses = Some(BackgroundRefused::Closed);
    for _ in 0..50 {
        clock.now += clock.schedule.turn(clock.now).unwrap();
    }
    assert!(clock.entered().is_empty());
    clock.told.borrow_mut().refuses = None;
    clock.now += SOON;
    clock.schedule.turn(clock.now);
    assert_eq!(clock.entered(), [(ADOPTION, true)]);
}

#[test]
fn another_generation_begins_both_again_and_the_end_of_the_session_ends_it() {
    let mut clock = Clock::new();
    clock.schedule.turn(clock.now);
    clock.next_after(Ran::Whole { again: false });
    // The run under way of the earlier generation is not waited for.
    clock.told.borrow_mut().generation = Some("b".to_owned());
    clock.schedule.turn(clock.now);
    assert_eq!(clock.entered().last(), Some(&(ADOPTION, true)));
    clock.next_after(Ran::Whole { again: false });
    assert_eq!(clock.entered().last(), Some(&(CLEANUP, true)));
    clock.told.borrow_mut().generation = None;
    assert_eq!(clock.schedule.turn(clock.now), None);
}

/// What is held beside the ledger does not depend on how much there is to do,
/// and the session's own work never takes the last worker.
#[test]
fn the_state_is_fixed_and_a_worker_is_always_left() {
    assert_eq!(Limits::production().execution_threads, WORKERS);
    assert!(crate::recovery::automatic::ENTERED + OCCUPIED < WORKERS);
    println!(
        "schedule {} B, with its generation {STATE_BYTES} B, with its thread's stack {OUTSIDE_LEDGER_BYTES} B; a run reserves {RUN_BYTES} B",
        size_of::<Schedule<Session>>()
    );
    assert!(RUN_BYTES < 12 << 20);
}

// ─── A real session ────────────────────────────────────────────────

#[test]
fn a_session_adopts_then_cleans_and_looks_again_at_what_did_not_answer() {
    let fx = Fixture::new();
    for id in 1..=3 {
        fx.project(id);
        fx.write(id, "project.json", fx.manifest(id));
    }
    std::fs::rename(fx.path(2), fx.path(2).with_extension("away")).unwrap();
    let mut driven = Driven::new(&fx.engine, &fx.composition);
    let done = |fx: &Fixture| fx.meta(CLEANUP.key()).is_some_and(|record| record["phase"] == "completed");
    driven.until("both passes are done", || done(&fx));
    assert_eq!((fx.names(1), fx.names(3)), (vec![".creatorcrate-owner".to_owned()], vec![".creatorcrate-owner".to_owned()]));
    assert_eq!(fx.left(ADOPTION, 2).unwrap(), "retryable project-directory-missing");
    assert_eq!(fx.left(CLEANUP, 2).unwrap(), "ownership-not-ready unbound");
    // It comes back: adopted after the pause, and only then cleaned.
    std::fs::rename(fx.path(2).with_extension("away"), fx.path(2)).unwrap();
    driven.later(AGAIN.0);
    driven.until("it is adopted", || fx.row(2).is_some_and(|(_, state)| state == "bound"));
    driven.later(AGAIN.0);
    driven.until("its manifest is removed", || fx.names(2) == [".creatorcrate-owner"]);
    driven.until("nothing is left to tell", || fx.left(CLEANUP, 2).is_none() && fx.left(ADOPTION, 2).is_none());
    // Retirement ends the schedule at its next turn.
    fx.engine.retire_by(Instant::now() + Duration::from_secs(10));
    assert!(!driven.turn());
}

/// While a Restore is held nothing is entered, and a run of another
/// generation than the one it reads changes nothing.
#[test]
fn a_run_belongs_to_one_generation() {
    let fx = Fixture::new();
    fx.project(1);
    fx.write(1, "project.json", fx.manifest(1));
    let mut session = session(&fx);
    let job = session.enter(&"f".repeat(32), ADOPTION, false).unwrap();
    assert_eq!(finished(&mut session, job), Ran::Failed);
    let job = session.enter(&"f".repeat(32), ADOPTION, true).unwrap();
    assert_eq!(finished(&mut session, job), Ran::Failed);
    assert_eq!((fx.meta(ADOPTION.key()), fx.row(1), fx.names(1).len()), (None, None, 1));
}

/// Asked to stop, a run ends between two projects; what it is done with stays
/// recorded, and the next one goes on from there.
#[test]
fn a_run_that_is_stopped_is_gone_on_with() {
    let fx = Fixture::new();
    let count = 60;
    for id in 1..=count {
        fx.project(id);
        fx.write(id, "project.json", json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [] }));
    }
    let mut session = session(&fx);
    let job = session.enter(GENERATION, ADOPTION, true).unwrap();
    while fx.db.number("SELECT count(*) FROM project_directory_ownership WHERE state = 'bound'") < 3 {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(fx.engine.background_yielded_by(Instant::now() + Duration::from_secs(10)));
    assert_eq!(finished(&mut session, job), Ran::Stopped);
    let cursor = fx.meta(ADOPTION.key()).unwrap()["cursor"].as_i64().unwrap();
    assert!((3..count).contains(&cursor), "{cursor}");
    assert!(!crate::persistence::ownership::tests::adopted(&fx.db.path));
    assert_eq!(run(&fx, ADOPTION, true), "whole");
    assert_eq!(fx.db.number("SELECT count(*) FROM project_directory_ownership WHERE state = 'bound'"), count);
    let counts = &fx.meta(ADOPTION.key()).unwrap()["counts"];
    assert_eq!(counts["adopted"].as_i64().unwrap() + counts["completed"].as_i64().unwrap(), count);
    for id in 1..=count {
        assert_eq!(fx.marker(id), Some(marker_text(&fx.row(id).unwrap().0)));
    }
}

/// Cleanup leaves a project alone while a job has it, and says so.
#[test]
fn a_project_a_job_has_is_cleaned_later() {
    struct Holding(std::sync::mpsc::Receiver<()>);
    impl Continuation for Holding {
        fn kind(&self) -> &'static str {
            "test"
        }
        fn identity(&self) -> Identity {
            Identity::default()
        }
        fn keeps_grant(&self) -> bool {
            true
        }
        fn resume(self: Box<Self>, _: &Execution<'_>, _: Completion) -> Next {
            let _ = self.0.recv_timeout(Duration::from_secs(30));
            Next::Done(Ok(()))
        }
    }
    let fx = Fixture::new();
    fx.bound(1);
    fx.write(1, "project.json", fx.manifest(1));
    run(&fx, ADOPTION, true);
    let (release, held) = std::sync::mpsc::channel();
    let job = fx.engine.submit(1, "1", crate::jobs::Work::Continuation(Box::new(Holding(held)))).unwrap().id;
    while fx.engine.status(job).unwrap().state != JobState::Running {
        thread::sleep(Duration::from_millis(1));
    }
    let mut session = session(&fx);
    let run_id = session.enter(GENERATION, CLEANUP, false).unwrap();
    assert_eq!(finished(&mut session, run_id), Ran::Whole { again: true });
    assert_eq!((fx.left(CLEANUP, 1).unwrap(), fx.names(1).len()), ("retryable project-busy".to_owned(), 2));
    release.send(()).unwrap();
    crate::category::tests::terminal(&fx.engine, job);
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert_eq!((fx.left(CLEANUP, 1), fx.names(1).len(), fx.row(1).unwrap().0), (None, 1, token(1)));
}
