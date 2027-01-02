//! The schedule of the automatic recovery over a simulated session and clock,
//! and [`Driven`], which runs it over a real one (`super::legacy`'s tests).

use std::collections::BTreeMap;

use super::*;
use crate::persistence::registration::RegistrationRequest;
use crate::recovery::Presence;
use crate::recovery::legacy::ReconciliationRequest;

/// A session, counting what is entered and said.
pub(crate) struct Counted {
    session: Session,
    entered: Vec<(i64, usize)>,
    lines: Vec<String>,
}

impl Host for Counted {
    type Proof = <Session as Host>::Proof;

    fn generation(&self) -> Option<String> {
        self.session.generation()
    }
    fn reset(&mut self) {
        self.session.reset();
    }
    fn survey(&mut self, after: Position) -> bool {
        self.session.survey(after)
    }
    fn surveyed(&mut self) -> Option<Option<(String, Page)>> {
        self.session.surveyed()
    }
    fn prove(&mut self, project: i64, standing: &ProjectStanding) -> Option<Self::Proof> {
        self.session.prove(project, standing)
    }
    fn proven(&mut self, proof: &Self::Proof) -> Option<Result<(), Unproven>> {
        self.session.proven(proof)
    }
    fn enter(&mut self, generation: &str, project: i64, operations: &[OperationId]) -> Result<u64, BackgroundRefused> {
        let entered = self.session.enter(generation, project, operations)?;
        self.entered.push((project, operations.len()));
        Ok(entered)
    }
    fn attempted(&mut self, job: u64) -> Option<Attempted> {
        self.session.attempted(job)
    }
    fn tell(&mut self, line: &str) {
        self.lines.push(line.to_owned());
    }
}

/// The schedule of a real session, its pauses passed by hand.
pub(crate) struct Driven {
    schedule: Schedule<Counted>,
    skew: Duration,
}

impl Driven {
    pub(crate) fn new(engine: &Arc<Engine>, reads: &Arc<Reads>, composition: &Arc<Composition>) -> Driven {
        let session = Session {
            engine: Arc::downgrade(engine),
            reads: Arc::clone(reads),
            composition: Arc::clone(composition),
            survey: None,
            proving: Arc::default(),
        };
        let host = Counted { session, entered: Vec::new(), lines: Vec::new() };
        Driven { schedule: Schedule::new(host, Instant::now()), skew: Duration::ZERO }
    }

    /// One turn; `false` once the session is ending.
    pub(crate) fn turn(&mut self) -> bool {
        self.schedule.turn(Instant::now() + self.skew).is_some()
    }

    pub(crate) fn until(&mut self, what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !check() {
            assert!(Instant::now() < deadline, "never: {what}; {:?}", self.schedule.host.lines);
            self.turn();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lets `time` pass at once.
    pub(crate) fn later(&mut self, time: Duration) {
        self.skew += time;
    }

    /// Passes every pause and lets the schedule look at everything again,
    /// `looks` times, until nothing is under way.
    pub(crate) fn rest(&mut self, looks: u32) {
        for _ in 0..looks {
            self.skew += Duration::from_secs(600);
            let look = self.schedule.look;
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                self.turn();
                let schedule = &self.schedule;
                let resting = !schedule.looking && !schedule.surveying && schedule.lanes.is_empty() && schedule.rows.is_empty();
                if schedule.look != look && resting && schedule.next > Instant::now() + self.skew {
                    break;
                }
                assert!(Instant::now() < deadline, "the schedule never rests");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// `(project, operations)` of every attempt entered.
    pub(crate) fn entered(&self) -> &[(i64, usize)] {
        &self.schedule.host.entered
    }

    pub(crate) fn lines(&self) -> &[String] {
        &self.schedule.host.lines
    }
}

/// A simulated session: what it holds, and how proofs and attempts end.
struct Simulated {
    now: Duration,
    generation: Option<String>,
    rows: BTreeMap<(i64, i64), Obligation>,
    survey: Option<Position>,
    /// Pages lost instead of read.
    lose: u32,
    /// Projects whose storage does not answer, is not theirs, or never
    /// returns.
    storage: HashMap<i64, Option<Unproven>>,
    /// How each operation's attempts end; settled where it says nothing.
    ends: HashMap<u128, Standing>,
    refused: Option<BackgroundRefused>,
    jobs: HashMap<u64, (i64, Vec<OperationId>, Duration)>,
    /// How long an attempt takes.
    takes: Duration,
    proofs: Vec<(Duration, i64)>,
    entered: Vec<(Duration, String, i64, Vec<OperationId>)>,
    largest: usize,
    lines: Vec<String>,
}

impl Host for Simulated {
    type Proof = i64;

    fn generation(&self) -> Option<String> {
        self.generation.clone()
    }
    fn reset(&mut self) {
        self.survey = None;
    }
    fn survey(&mut self, after: Position) -> bool {
        self.survey = Some(after);
        true
    }
    fn surveyed(&mut self) -> Option<Option<(String, Page)>> {
        let after = self.survey.take()?;
        if self.lose > 0 {
            self.lose -= 1;
            return Some(None);
        }
        let mut page = Page::default();
        let start = positions(after);
        for (at, row) in self.rows.range((std::ops::Bound::Excluded(start), std::ops::Bound::Unbounded)).take(PAGE as usize) {
            page.next = Some(position(*at));
            page.obligations.push(row.clone());
        }
        if page.obligations.len() < PAGE as usize {
            page.next = None;
        }
        self.largest = self.largest.max(page.obligations.len());
        Some(Some((self.generation.clone()?, page)))
    }
    fn prove(&mut self, project: i64, _: &ProjectStanding) -> Option<i64> {
        self.proofs.push((self.now, project));
        Some(project)
    }
    fn proven(&mut self, project: &i64) -> Option<Result<(), Unproven>> {
        match self.storage.get(project) {
            None => Some(Ok(())),
            Some(Some(unproven)) => Some(Err(*unproven)),
            Some(None) => None,
        }
    }
    fn enter(&mut self, generation: &str, project: i64, operations: &[OperationId]) -> Result<u64, BackgroundRefused> {
        if let Some(refused) = self.refused {
            return Err(refused);
        }
        self.entered.push((self.now, generation.to_owned(), project, operations.to_vec()));
        let job = self.entered.len() as u64;
        self.jobs.insert(job, (project, operations.to_vec(), self.now + self.takes));
        assert!(self.jobs.len() <= ENTERED, "{} attempts at once", self.jobs.len());
        Ok(job)
    }
    fn attempted(&mut self, job: u64) -> Option<Attempted> {
        if self.jobs.get(&job)?.2 > self.now {
            return None;
        }
        let (_, operations, _) = self.jobs.remove(&job)?;
        let operations: Vec<_> = operations
            .into_iter()
            .map(|id| {
                let standing = self.ends.get(&key(&id)).copied().unwrap_or(Standing::Settled);
                (id, standing)
            })
            .collect();
        self.rows.retain(|_, row| !operations.contains(&(row.id.clone(), Standing::Settled)));
        Some(Attempted { project: None, operations, rest: Cause::Unexplained })
    }
    fn tell(&mut self, line: &str) {
        self.lines.push(line.to_owned());
    }
}

/// A position carries what the store gave it; the simulation gives it as the
/// store does.
fn position((project, row): (i64, i64)) -> Position {
    Position::at(project, row)
}

fn positions(position: Position) -> (i64, i64) {
    position.parts()
}

const GENERATION: &str = "00000000000000000000000000000001";

fn id(n: i64) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

fn row(n: i64, project: i64) -> Obligation {
    Obligation {
        id: id(n),
        project,
        standing: ProjectStanding { directory: Some(format!("{project}-p")), archived: false, owner: Some("t".to_owned()) },
        adopted: true,
        label: "legacy".to_owned(),
        phase: "attention".to_owned(),
        round: 0,
        updated_at: 1,
        position: position((project, n)),
    }
}

struct Simulation {
    schedule: Schedule<Simulated>,
    start: Instant,
    lanes: usize,
}

impl Simulation {
    fn new(rows: impl IntoIterator<Item = Obligation>) -> Simulation {
        let host = Simulated {
            now: Duration::ZERO,
            generation: Some(GENERATION.to_owned()),
            rows: rows.into_iter().map(|row| (positions(row.position), row)).collect(),
            survey: None,
            lose: 0,
            storage: HashMap::new(),
            ends: HashMap::new(),
            refused: None,
            jobs: HashMap::new(),
            takes: Duration::from_millis(50),
            proofs: Vec::new(),
            entered: Vec::new(),
            largest: 0,
            lines: Vec::new(),
        };
        let start = Instant::now();
        Simulation { schedule: Schedule::new(host, start), start, lanes: 0 }
    }

    /// Lets `time` pass, and how many turns it took.
    fn pass(&mut self, time: Duration) -> u32 {
        let end = self.schedule.host.now + time;
        let mut turns = 0;
        while self.schedule.host.now < end {
            let now = self.start + self.schedule.host.now;
            let Some(pause) = self.schedule.turn(now) else { break };
            self.lanes = self.lanes.max(self.schedule.lanes.len());
            assert!(self.schedule.lanes.len() <= LANES && self.schedule.known.len() <= REMEMBERED);
            self.schedule.host.now += pause;
            turns += 1;
        }
        turns
    }

    fn attempts(&self, n: i64) -> usize {
        self.schedule.host.entered.iter().filter(|(_, _, _, operations)| operations.contains(&id(n))).count()
    }
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

fn report_of(phase: Phase, conditions: Vec<Condition>) -> Report {
    Report { operation_id: id(1), phase, outcome: None, conditions, observed: false }
}

#[test]
fn every_condition_has_one_typed_standing() {
    let text = || "storage unavailable, retry".to_owned();
    let request = || RegistrationRequest {
        operation_id: id(1),
        generation: GENERATION.to_owned(),
        round: 1,
        permit_token: "0".repeat(32),
    };
    let failure = |recoverable| Condition::DatabaseFailure { failure: "f", recoverable, detail: text() };
    let unresolved = |recoverable| Condition::RegistrationUnresolved { round: 1, failure: "f", recoverable, uncertain: false, detail: text() };
    use Standing::{Deferred, Ended as Final};
    for (condition, expected) in [
        (Condition::Unavailable(text()), Deferred(Cause::Storage)),
        (failure(true), Deferred(Cause::Database)),
        (failure(false), Final(Ended::Contradicted)),
        (unresolved(true), Deferred(Cause::Database)),
        (unresolved(false), Final(Ended::Contradicted)),
        (Condition::Deferred { detail: text(), never: false }, Deferred(Cause::Capacity)),
        (Condition::Deferred { detail: text(), never: true }, Final(Ended::Unauthorized)),
        (Condition::InProgress { job: 3 }, Deferred(Cause::Owned)),
        (Condition::RestorationRefused { ordinal: 0, path: text(), error: text() }, Deferred(Cause::Refused)),
        (Condition::CandidateDue { ordinal: 0, stage: text() }, Deferred(Cause::Refused)),
        (Condition::CompensationDue { ordinal: 0, path: text() }, Deferred(Cause::Refused)),
        // Text that reads as if it could be tried again decides nothing.
        (Condition::Refused(text()), Final(Ended::Unauthorized)),
        (Condition::Unauthorized { ordinal: 0, path: text() }, Final(Ended::Unauthorized)),
        (Condition::OtherGeneration(Presence::Present), Final(Ended::Unauthorized)),
        (Condition::Archived, Final(Ended::Unauthorized)),
        (Condition::UnadoptedDirectory, Final(Ended::Decision)),
        (Condition::RegistrationDue(request()), Final(Ended::Decision)),
        (Condition::RegistrationRefused { round: 1 }, Final(Ended::Decision)),
        (Condition::Uncertain { ordinal: 0, path: text() }, Final(Ended::Decision)),
        (Condition::Retained { ordinal: 0, path: text() }, Final(Ended::Decision)),
        (Condition::KeptStage { ordinal: 0, path: text() }, Final(Ended::Decision)),
        (Condition::PrivateDataMissing, Final(Ended::Decision)),
        (Condition::Residue(text()), Deferred(Cause::Refused)),
        (Condition::AcceptanceRequired, Final(Ended::Decision)),
    ] {
        let shown = format!("{condition:?}");
        assert_eq!(standing(&report_of(Phase::Attention, vec![condition])), expected, "{shown}");
    }
    assert_eq!(standing(&report_of(Phase::Attention, vec![])), Deferred(Cause::Unexplained));
    assert_eq!(standing(&report_of(Phase::Settled, vec![Condition::Residue(text())])), Standing::Settled);
    // What may pass is waited for before the rest is final; a contradiction
    // is final whatever may pass.
    let mixed = vec![Condition::AcceptanceRequired, Condition::Unavailable(text()), Condition::Refused(text())];
    assert_eq!(standing(&report_of(Phase::Attention, mixed)), Deferred(Cause::Storage));
    let mixed = vec![Condition::Unavailable(text()), failure(false)];
    assert_eq!(standing(&report_of(Phase::Attention, mixed)), Final(Ended::Contradicted));
    // The type a scan's request is given with, so its condition is covered.
    let _: fn(ReconciliationRequest) -> Condition = Condition::ReconciliationDue;
}

#[test]
fn storage_that_does_not_answer_is_tried_with_a_growing_capped_pause_until_it_returns() {
    let mut run = Simulation::new([row(1, 7), row(2, 7), row(3, 8)]);
    run.schedule.host.storage.insert(7, Some(Unproven::Storage));
    run.pass(HOUR);
    let proofs: Vec<Duration> = run.schedule.host.proofs.iter().filter(|(_, p)| *p == 7).map(|(at, _)| *at).collect();
    let pauses: Vec<Duration> = proofs.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(pauses[0] >= Duration::from_secs(1) && pauses[0] < Duration::from_secs(3), "{pauses:?}");
    assert!(pauses.iter().skip(6).all(|pause| *pause >= MINUTE && *pause < MINUTE + Duration::from_secs(3)), "{pauses:?}");
    assert!((55..=70).contains(&proofs.len()), "{}", proofs.len());
    // Nothing of the project was entered, and the other one was done at once.
    assert_eq!((run.attempts(1), run.attempts(2), run.attempts(3)), (0, 0, 1));
    assert!(run.schedule.host.entered[0].0 < Duration::from_secs(1));
    assert_eq!(run.schedule.host.lines.iter().filter(|line| line.contains("does not answer")).count(), 1, "said once");

    run.schedule.host.storage.clear();
    run.pass(MINUTE + Duration::from_secs(5));
    assert_eq!((run.attempts(1), run.attempts(2)), (1, 1));
    assert!(run.schedule.host.rows.is_empty() && run.schedule.known.is_empty());
}

#[test]
fn what_no_attempt_can_change_is_attempted_once_until_it_changes() {
    let mut run = Simulation::new((1..=4).map(|n| row(n, n)));
    run.schedule.host.ends = HashMap::from([
        (key(&id(1)), Standing::Ended(Ended::Contradicted)),
        (key(&id(2)), Standing::Ended(Ended::Unauthorized)),
        (key(&id(3)), Standing::Ended(Ended::Decision)),
        (key(&id(4)), Standing::Deferred(Cause::Refused)),
    ]);
    run.pass(24 * HOUR);
    assert_eq!([1, 2, 3, 4].map(|n| run.attempts(n)), [1, 1, 1, 3]);
    // Another look found it changed, by whoever acted on it.
    run.schedule.host.rows.get_mut(&(1, 1)).unwrap().updated_at = 2;
    run.schedule.host.rows.get_mut(&(2, 2)).unwrap().standing.owner = Some("another".to_owned());
    run.pass(HOUR);
    assert_eq!([1, 2, 3, 4].map(|n| run.attempts(n)), [2, 2, 1, 3]);
}

#[test]
fn contention_and_busy_owners_are_tried_again_without_a_limit() {
    for (cause, longest) in [(Cause::Database, 300), (Cause::Owned, 30), (Cause::Capacity, 30)] {
        let mut run = Simulation::new([row(1, 7)]);
        run.schedule.host.ends.insert(key(&id(1)), Standing::Deferred(cause));
        run.pass(HOUR);
        let attempts = run.attempts(1) as u64;
        assert!((3600 / (longest + 5)..=3600 / longest + 10).contains(&attempts), "{cause:?}: {attempts}");
        run.schedule.host.ends.clear();
        run.pass(Duration::from_secs(longest + 5));
        assert_eq!(run.attempts(1) as u64, attempts + 1);
    }
}

#[test]
fn a_large_backlog_is_attempted_whole_in_bounded_pages_and_batches() {
    let mut run = Simulation::new((1..=5000).map(|n| row(n, n % 7 + 1)));
    run.schedule.host.takes = Duration::ZERO;
    // Every third stays, waiting for its user.
    run.schedule.host.ends = (1..=5000).filter(|n| n % 3 == 0).map(|n| (key(&id(n)), Standing::Ended(Ended::Decision))).collect();
    run.pass(HOUR);
    let host = &run.schedule.host;
    assert_eq!(host.rows.len(), 1666);
    assert_eq!(host.entered.iter().map(|(_, _, _, operations)| operations.len()).sum::<usize>(), 5000, "each exactly once");
    assert!(host.entered.iter().all(|(_, _, _, operations)| operations.len() <= BATCH));
    assert!(host.largest <= PAGE as usize && run.lanes <= LANES);
    assert_eq!(run.schedule.known.len(), 1666);
}

#[test]
fn storage_that_never_returns_holds_up_no_other_project_and_is_not_polled_at_full_pace() {
    let mut run = Simulation::new((1..=40).map(|n| row(n, n)));
    for project in [1, 5, 9] {
        run.schedule.host.storage.insert(project, None);
    }
    run.pass(MINUTE);
    assert_eq!(run.schedule.host.rows.len(), 3, "every project that answers");
    let turns = run.pass(HOUR);
    assert!(turns < 5000, "{turns} turns in an hour");
    assert_eq!(run.schedule.host.proofs.iter().filter(|(_, p)| *p == 1).count(), 1, "one proof is under way at most");
    run.schedule.host.storage.clear();
    run.pass(MINUTE);
    assert!(run.schedule.host.rows.is_empty());
}

#[test]
fn another_generation_discards_the_schedule_whole() {
    let mut run = Simulation::new([row(1, 7), row(2, 8), row(3, 9)]);
    run.schedule.host.storage = HashMap::from([(7, Some(Unproven::Storage)), (8, None)]);
    run.schedule.host.ends.insert(key(&id(3)), Standing::Ended(Ended::Decision));
    run.pass(HOUR);
    assert_eq!(run.attempts(3), 1);
    // While it is replaced nothing is entered or read.
    run.schedule.host.refused = Some(BackgroundRefused::Closed);
    run.schedule.host.lose = u32::MAX;
    run.schedule.host.storage.clear();
    run.pass(MINUTE);
    assert_eq!(run.schedule.host.entered.len(), 1);

    let another = "2".repeat(32);
    run.schedule.host.generation = Some(another.clone());
    (run.schedule.host.refused, run.schedule.host.lose) = (None, 0);
    run.schedule.host.ends.clear();
    run.pass(Duration::from_secs(10));
    let since = &run.schedule.host.entered[1..];
    assert_eq!(since.len(), 3, "each found again at once, whatever it waited for: {since:?}");
    assert!(since.iter().all(|(_, generation, _, _)| *generation == another));

    run.schedule.host.generation = None;
    assert_eq!(run.schedule.turn(run.start + 3 * HOUR), None, "an ending session is over");
}

#[test]
fn a_look_that_was_not_read_whole_forgets_no_pause() {
    let mut run = Simulation::new((1..=100).map(|n| row(n, n)));
    run.schedule.host.takes = Duration::ZERO;
    run.schedule.host.ends = (1..=100).map(|n| (key(&id(n)), Standing::Ended(Ended::Contradicted))).collect();
    run.pass(MINUTE);
    assert_eq!(run.schedule.host.entered.len(), 100);
    for _ in 0..50 {
        run.schedule.host.lose = 1;
        run.pass(MINUTE);
    }
    assert_eq!(run.schedule.host.entered.len(), 100);
}

#[test]
fn a_project_nothing_may_act_on_is_neither_proven_nor_entered_until_that_changes() {
    let mut rows: Vec<Obligation> = (1..=4).map(|n| row(n, n)).collect();
    rows[0].standing.archived = true;
    rows[1].standing.owner = None;
    rows[2].standing.directory = None;
    // A client registers this one's rounds.
    (rows[3].adopted, rows[3].label) = (false, "Client-registered fixture".to_owned());
    let mut run = Simulation::new(rows);
    run.pass(HOUR);
    assert!(run.schedule.host.proofs.is_empty() && run.schedule.known.is_empty());
    run.schedule.host.rows.get_mut(&(1, 1)).unwrap().standing.archived = false;
    run.pass(MINUTE);
    assert_eq!(run.attempts(1), 1);

    let mut native = row(9, 9);
    (native.adopted, native.label) = (false, crate::category::LABEL.to_owned());
    let mut second = native.clone();
    (second.id, second.position) = (id(10), position((9, 10)));
    let mut run = Simulation::new([native, second]);
    run.pass(MINUTE);
    assert!(run.schedule.host.entered.iter().all(|(_, _, _, operations)| operations.len() == 1), "each alone");
    assert_eq!((run.attempts(9), run.attempts(10)), (1, 1));
}

#[test]
fn what_is_remembered_is_bounded_and_never_costs_a_pause() {
    let count = REMEMBERED as i64 + 200;
    let mut run = Simulation::new((1..=count).map(|n| row(n, 7)));
    run.schedule.host.takes = Duration::ZERO;
    run.schedule.host.ends = (1..=count).map(|n| (key(&id(n)), Standing::Ended(Ended::Decision))).collect();
    run.pass(HOUR);
    let attempted = |run: &Simulation| run.schedule.host.entered.iter().map(|(_, _, _, operations)| operations.len()).sum::<usize>();
    let first = attempted(&run);
    assert!((REMEMBERED - (LANES + 1) * BATCH..=REMEMBERED).contains(&first), "{first}");
    assert_eq!(run.schedule.host.lines.iter().filter(|line| line.contains("remembered")).count(), 1);
    run.pass(HOUR);
    assert_eq!(attempted(&run), first, "none a second time");
}
