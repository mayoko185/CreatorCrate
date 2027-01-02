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

fn due(first: bool) -> Due {
    Due { first, ..Due::new(Instant::now()) }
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
    work_on(engine, composition, Work::Ownership(of), first, false)
}

/// Does one scan of the Watermarks, as the session does it by itself.
pub(crate) fn scan_on(engine: &Arc<Engine>, composition: &Arc<Composition>, first: bool, failed: bool) -> String {
    work_on(engine, composition, Work::Watermarks, first, failed)
}

fn work_on(engine: &Arc<Engine>, composition: &Arc<Composition>, work: Work, first: bool, failed: bool) -> String {
    let mut session = Session { engine: Arc::downgrade(engine), composition: Arc::clone(composition) };
    let job = session.enter(GENERATION, work, Due { failed: u32::from(failed), ..due(first) }).unwrap();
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

    /// Begins a scan of the Watermarks, once what is under way has ended.
    pub(crate) fn rescan(&mut self) {
        while !matches!(self.schedule.under_way, Some((SCAN, _))) {
            if self.schedule.under_way.is_none() {
                self.schedule.watermarks.at = Instant::now();
            }
            assert!(self.turn());
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub(crate) fn later(&mut self, time: Duration) {
        self.skew += time;
    }
}

const ADOPTION: Lifecycle = Lifecycle::Adoption;
const CLEANUP: Lifecycle = Lifecycle::Cleanup;
const ADOPT: Work = Work::Ownership(ADOPTION);
const CLEAN: Work = Work::Ownership(CLEANUP);
const SCAN: Work = Work::Watermarks;
/// How often the simulated session scans the Watermarks.
const OFTEN: Duration = Duration::from_secs(3 * 60 * 60);

// ─── A simulated session ───────────────────────────────────────────

#[derive(Default)]
struct Told {
    generation: Option<String>,
    entered: Vec<(Work, bool)>,
    stopped: Vec<u64>,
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
    fn enter(&mut self, generation: &str, work: Work, due: Due) -> Result<u64, BackgroundRefused> {
        let mut told = self.0.borrow_mut();
        assert_eq!(Some(generation), told.generation.as_deref());
        if let Some(refused) = told.refuses {
            return Err(refused);
        }
        told.entered.push((work, due.first));
        Ok(told.entered.len() as u64)
    }
    fn stop(&mut self, job: u64) {
        self.0.borrow_mut().stopped.push(job);
    }
    fn interval(&self) -> Duration {
        OFTEN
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

    fn entered(&self) -> Vec<(Work, bool)> {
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
    assert_eq!(clock.entered(), [(ADOPT, true)]);
    // While it is under way nothing else is entered, however long.
    for _ in 0..200 {
        clock.now += IDLE;
        clock.schedule.turn(clock.now);
    }
    assert_eq!(clock.entered().len(), 1);
    assert_eq!(clock.next_after(Ran::Whole { again: true }), Duration::ZERO);
    assert_eq!(clock.entered()[1], (CLEAN, true));
    assert_eq!(clock.next_after(Ran::Whole { again: false }), Duration::ZERO);
    assert_eq!(clock.entered()[2], (SCAN, true), "only once neither lifecycle is due");
    // Adoption is due again a minute after it ended, cleanup and a scan later.
    let near = |found: Duration, seconds: u64| {
        let expected = Duration::from_secs(seconds);
        assert!(found >= expected && found <= expected + IDLE, "{found:?} is not {expected:?}");
    };
    near(clock.next_after(Ran::Whole { again: false }), 60);
    assert_eq!(clock.entered()[3], (ADOPT, false));
    for expected in [120, 240, 480, 960, 1800, 1800, 1800] {
        let (mut waited, mut of) = (clock.next_after(Ran::Whole { again: true }), clock.entered().last().unwrap().0);
        if of == CLEAN {
            waited += clock.next_after(Ran::Whole { again: false });
            of = clock.entered().last().unwrap().0;
        }
        assert_eq!(of, ADOPT);
        near(waited, expected);
    }
}

/// Entering adoption and cleanup, both of which find nothing left.
fn scanning() -> Clock {
    let mut clock = Clock::new();
    clock.schedule.turn(clock.now);
    clock.next_after(Ran::Whole { again: false });
    clock.next_after(Ran::Whole { again: false });
    assert_eq!(clock.entered(), [(ADOPT, true), (CLEAN, true), (SCAN, true)]);
    clock
}

#[test]
fn a_scan_of_the_watermarks_makes_way_as_soon_as_a_lifecycle_is_due() {
    for due in [ADOPT, CLEAN] {
        let mut clock = scanning();
        // It goes on for as long as nothing else has to be done.
        while clock.now + IDLE < clock.schedule.adoption.at {
            clock.now += clock.schedule.turn(clock.now).unwrap();
        }
        assert!(clock.told.borrow().stopped.is_empty());
        clock.schedule.due(due).at = clock.now;
        assert_eq!(clock.schedule.turn(clock.now), Some(TURN), "its end is waited for closely");
        assert_eq!(clock.told.borrow().stopped, [3]);
        assert_eq!(clock.entered().len(), 3, "one at a time still");
        assert_eq!(clock.next_after(Ran::Stopped), Duration::ZERO);
        assert_eq!(clock.entered()[3], (due, false));
        // It is the first still, and comes as soon as nothing is due.
        while clock.entered().last().unwrap().0 != SCAN {
            clock.next_after(Ran::Whole { again: false });
        }
        assert_eq!(clock.entered().last(), Some(&(SCAN, true)));
        assert_eq!(clock.told.borrow().lines, 0);
    }
}

#[test]
fn the_watermarks_are_scanned_as_often_as_the_deployment_says_and_sooner_after_a_failure() {
    let mut clock = scanning();
    // Until the next scan, whatever else is done meanwhile.
    let again = |clock: &mut Clock, ran: Ran| {
        let mut waited = clock.next_after(ran);
        while clock.entered().last().unwrap().0 != SCAN {
            waited += clock.next_after(Ran::Whole { again: false });
        }
        waited
    };
    let waited = again(&mut clock, Ran::Failed);
    assert!(waited >= FAILED.0 && waited <= FAILED.0 + IDLE, "{waited:?}");
    assert_eq!(clock.entered().last(), Some(&(SCAN, true)));
    again(&mut clock, Ran::Failed);
    assert_eq!(clock.told.borrow().lines, 1, "told once");
    for _ in 0..2 {
        let waited = again(&mut clock, Ran::Whole { again: false });
        assert!(waited >= OFTEN && waited <= OFTEN + IDLE, "{waited:?}");
        assert_eq!(clock.entered().last(), Some(&(SCAN, false)));
    }
}

#[test]
fn a_failure_is_told_once_and_tried_again_and_a_refusal_waits_shortly() {
    let mut clock = Clock::new();
    clock.schedule.turn(clock.now);
    assert_eq!(clock.next_after(Ran::Failed), Duration::ZERO, "cleanup is due");
    assert_eq!(clock.next_after(Ran::Deferred), Duration::ZERO, "and the scan");
    clock.next_after(Ran::Whole { again: false });
    assert_eq!(clock.entered().last(), Some(&(ADOPT, true)), "it is still the first");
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
    assert_eq!(clock.entered(), [(ADOPT, true)]);
}

#[test]
fn another_generation_begins_everything_again_and_the_end_of_the_session_ends_it() {
    let mut clock = scanning();
    // Nothing is due for long, and everything is at once in another.
    clock.told.borrow_mut().ends = Some(Ran::Whole { again: false });
    clock.schedule.turn(clock.now);
    assert!(clock.schedule.under_way.is_none());
    clock.told.borrow_mut().generation = Some("a2".to_owned());
    clock.schedule.turn(clock.now);
    for work in [ADOPT, CLEAN, SCAN] {
        assert_eq!(clock.entered().last(), Some(&(work, true)));
        if work != SCAN {
            assert_eq!(clock.next_after(Ran::Whole { again: false }), Duration::ZERO);
        }
    }
    // The run under way of the earlier generation is not waited for.
    clock.told.borrow_mut().generation = Some("b".to_owned());
    clock.schedule.turn(clock.now);
    for work in [ADOPT, CLEAN, SCAN] {
        assert_eq!(clock.entered().last(), Some(&(work, true)));
        if work != SCAN {
            clock.next_after(Ran::Whole { again: false });
        }
    }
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
    assert_eq!(STATE_BYTES, 200);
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

/// A scan of the Watermarks that has long to go stops within a file once a
/// lifecycle is due, records nothing, and is done once that is over.
#[test]
fn adoption_does_not_wait_for_a_scan_of_the_watermarks() {
    let fx = Fixture::new();
    fx.project(1);
    fx.write(1, "project.json", fx.manifest(1));
    std::fs::rename(fx.path(1), fx.path(1).with_extension("away")).unwrap();
    let place = fx.roots.path.join("projects/watermarks");
    std::fs::create_dir(&place).unwrap();
    std::fs::write(place.join("a.png"), crate::archive::tests::png(2, 1)).unwrap();
    for n in 0..4 {
        std::fs::File::create(place.join(format!("huge-{n}.png"))).unwrap().set_len(i32::MAX as u64).unwrap();
    }
    let watermarks = || fx.db.number("SELECT count(*) FROM watermarks");
    let mut driven = Driven::new(&fx.engine, &fx.composition);
    while !matches!(driven.schedule.under_way, Some((SCAN, _))) {
        assert!(driven.turn());
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(50));
    std::fs::rename(fx.path(1).with_extension("away"), fx.path(1)).unwrap();
    let asked = Instant::now();
    driven.later(AGAIN.0);
    driven.until("it is adopted", || fx.row(1).is_some_and(|(_, state)| state == "bound"));
    assert!(asked.elapsed() < Duration::from_secs(3), "{:?}", asked.elapsed());
    assert_eq!(watermarks(), 0, "the scan recorded nothing");
    for n in 0..4 {
        std::fs::remove_file(place.join(format!("huge-{n}.png"))).unwrap();
    }
    driven.until("the Watermarks are scanned", || watermarks() == 1);
    assert_eq!(fx.events().iter().filter(|event| event.contains("watermark.initial_scan.completed")).count(), 1);
}

/// While a Restore is held nothing is entered, and a run of another
/// generation than the one it reads changes nothing.
#[test]
fn a_run_belongs_to_one_generation() {
    let fx = Fixture::new();
    fx.project(1);
    fx.write(1, "project.json", fx.manifest(1));
    let mut session = session(&fx);
    let job = session.enter(&"f".repeat(32), ADOPT, due(false)).unwrap();
    assert_eq!(finished(&mut session, job), Ran::Failed);
    let job = session.enter(&"f".repeat(32), ADOPT, due(true)).unwrap();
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
    let job = session.enter(GENERATION, ADOPT, due(true)).unwrap();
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
    let run_id = session.enter(GENERATION, CLEAN, due(false)).unwrap();
    assert_eq!(finished(&mut session, run_id), Ran::Whole { again: true });
    assert_eq!((fx.left(CLEANUP, 1).unwrap(), fx.names(1).len()), ("retryable project-busy".to_owned(), 2));
    release.send(()).unwrap();
    crate::category::tests::terminal(&fx.engine, job);
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert_eq!((fx.left(CLEANUP, 1), fx.names(1).len(), fx.row(1).unwrap().0), (None, 1, token(1)));
}
