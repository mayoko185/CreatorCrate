//! The recovery of adopted operations as "Check again" and an explicit
//! disposal run it: jobs parsed and composed as a session composes them, over
//! a real engine, write owner and project storage.

use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::durable::Names;
use crate::jobs::{
    Binding, Completion, Continuation, Engaged, Engine, Execution, Footprint, Identity, JobState, Limits, Need, Next,
    Resource, Snapshot, Wait, Work, WriteView,
};
use crate::recovery::job::{self, Composition, Outcome};

mod automatic;

const WAIT: Duration = Duration::from_secs(30);

/// One project whose adopted operations each hold one staged Watermark
/// original that is restored to its free live target.
struct Adopted {
    fx: Fixture,
    project: i64,
    generation: String,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submission: u64,
    operations: Vec<(OperationId, String, String)>,
}

impl Adopted {
    fn new(targets: &[&str], threads: usize) -> Adopted {
        let mut fx = Fixture::new();
        let project = fx.project("p");
        let mut operations = Vec::new();
        for (token, target) in (1u8..).zip(targets) {
            let group = fx.group(project, "watermark", None, BEFORE);
            let copy = format!("{WATERMARK}/{}", staged(token, "0.original"));
            fx.file(project, &copy, target);
            fx.evidence(
                project,
                &group,
                "staged-original",
                "watermark-restoration-failed",
                &copy,
                (Some(target), None),
                Some(target.len()),
                Ident::Of(&copy),
                "recovery-critical",
                "present",
            );
            operations.push((operation_id(&group), (*target).to_owned(), copy));
        }
        Adopted::over(fx, project, operations, threads)
    }

    /// Adopts what `fx` holds of legacy records, `operations` among them.
    fn over(fx: Fixture, project: i64, operations: Vec<(OperationId, String, String)>, threads: usize) -> Adopted {
        let mut store = fx.store();
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let generation = store.generation().to_owned();
        store.close().unwrap();
        let projects = fx.scratch.path.join("projects");
        let composition = Composition::open(&fx.db, &generation, &projects, &fx.native, ROOT_LABEL).unwrap();
        let engine = Engine::new(Limits {
            execution_threads: threads,
            affected_paths: 100,
            ..Limits::QUALIFICATION
        })
        .unwrap();
        Adopted {
            fx,
            project,
            generation,
            composition: Arc::new(composition),
            engine: Arc::new(engine),
            submission: 0,
            operations,
        }
    }

    /// Starts the write owner, whose own connection first runs `sql`.
    fn writing(self, sql: &str) -> Adopted {
        let store = Store::open_writer(&self.fx.db, &self.generation).unwrap();
        store.run_on_connection(sql);
        self.engine.start_writer_with(store).unwrap();
        self
    }

    fn work(&self, action: Value) -> (String, Work) {
        let grant = self.project.to_string();
        let mut request = json!({
            "kind": "recovery",
            "project": grant,
            "scope": { "project_id": self.project, "directory": grant, "archived": false },
        });
        request.as_object_mut().unwrap().extend(action.as_object().unwrap().clone());
        let request = job::parse(request.as_object().unwrap(), &grant, &self.engine).unwrap();
        (grant, job::work(&self.composition, request))
    }

    fn submit(&mut self, action: Value) -> u64 {
        let (grant, work) = self.work(action);
        self.submission += 1;
        self.engine.submit(self.submission, &grant, work).unwrap().id
    }

    /// Admits `action` gated, as a connected session does, and authorizes it.
    fn submit_gated(&mut self, action: Value) -> u64 {
        let (grant, work) = self.work(action);
        self.submission += 1;
        let id = self.engine.submit_gated(self.submission, &grant, work).unwrap().id;
        let mut token = None;
        until("it waits at its gate", || {
            if let Some(crate::jobs::GateView::Waiting { token: found, .. }) = self.engine.status(id).unwrap().gate {
                token = Some(found);
            }
            token.is_some()
        });
        self.engine.proceed(id, &token.unwrap(), None, 0, b"", true).unwrap();
        id
    }

    /// A job holding the grant of `project` until the sender is used.
    fn occupy(&mut self, project: &str) -> (u64, Sender<()>) {
        let (started_tx, started) = channel();
        let (finish, finished) = channel::<()>();
        self.submission += 1;
        let body = Work::Test(Box::new(move |_| {
            started_tx.send(()).unwrap();
            let _ = finished.recv();
            Ok(())
        }));
        let id = self.engine.submit(self.submission, project, body).unwrap().id;
        started.recv_timeout(WAIT).unwrap();
        (id, finish)
    }

    fn finished(&self, job: u64) -> Snapshot {
        until("the job ends", || !matches!(self.engine.status(job).unwrap().state, JobState::Queued | JobState::Running));
        self.engine.status(job).unwrap()
    }

    fn item(&self, operation: usize) -> (ItemState, bool) {
        let item = self.fx.store().items(&self.operations[operation].0).unwrap().remove(0);
        (item.state, item.pending)
    }

    fn restored(&self, operation: usize) -> bool {
        self.fx.read(self.project, &self.operations[operation].1).is_some()
    }

    /// Nothing of the session holds an operation or any capacity.
    fn idle(&self) {
        assert!(self.engine.owned_operations(&self.generation).is_empty());
        for resource in [
            Resource::Continuations,
            Resource::DatabaseRequests,
            Resource::Outcomes,
            Resource::Structures,
        ] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
    }
}

fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Another project's job that reads the whole storage of a project's
/// directory, as a reader bound to it by another grant does, until it is told
/// to end.
struct Reading {
    directory: String,
}

impl Footprint for Reading {
    fn binding(&self) -> Binding<'_> {
        Binding {
            project: "",
            root: ROOT_LABEL,
            directory: &self.directory,
            names: Names::default(),
        }
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        true
    }

    fn writes(&self, _: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        false
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

struct Reader {
    directory: String,
    started: Sender<()>,
    finish: std::sync::mpsc::Receiver<()>,
}

impl Continuation for Reader {
    fn kind(&self) -> &'static str {
        "reader"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        if matches!(completion, Completion::Started) {
            let footprint = Arc::new(Reading { directory: self.directory.clone() });
            return Next::Await(self, Wait::Authorize { needs: Vec::new(), footprint });
        }
        assert!(matches!(completion, Completion::Reserved(_)), "{completion:?}");
        self.started.send(()).unwrap();
        let _ = self.finish.recv();
        Next::Done(Ok(()))
    }
}

impl Adopted {
    /// Starts a [`Reader`] of this project's storage.
    fn read(&mut self) -> Sender<()> {
        let (started, reading) = channel();
        let (finish, finished) = channel();
        let reader = Reader {
            directory: self.project.to_string(),
            started,
            finish: finished,
        };
        self.submission += 1;
        self.engine.submit(self.submission, "reader", Work::Continuation(Box::new(reader))).unwrap();
        reading.recv_timeout(WAIT).unwrap();
        finish
    }
}

fn check() -> Value {
    json!({ "action": "check" })
}

fn reports(job: &Snapshot) -> &[Report] {
    match job.result.as_ref().and_then(|retained| retained.0.downcast_ref::<Outcome>()) {
        Some(Outcome::Checked { reports, .. }) => reports,
        _ => panic!("not a check: {job:?}"),
    }
}

fn held(db: &Path) -> Connection {
    let connection = Connection::open(db).unwrap();
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    connection
}

/// Each adopted operation is recovered in turn, reported by the check as the
/// records hold it, and nothing is left held.
#[test]
fn a_check_recovers_each_adopted_operation_through_the_write_owner() {
    let mut adopted = Adopted::new(&["a.png", "b.png", "c.png"], 2).writing("");
    let job = adopted.submit(check());
    let checked = adopted.finished(job);
    assert_eq!(checked.state, JobState::Succeeded, "{checked:?}");
    let summary = job::summary(checked.result.as_ref().unwrap()).unwrap();
    assert_eq!((&summary["operations"], &summary["observed"]), (&json!(3), &json!(3)));
    for (index, (id, _, copy)) in adopted.operations.iter().enumerate() {
        assert!(adopted.restored(index));
        assert_eq!(adopted.fx.read(adopted.project, copy), None);
        assert_eq!(adopted.item(index), (ItemState::Applied, true));
        // The restored target awaits its scan, as the records ask for it.
        let due = due(&adopted.fx.store(), &adopted.fx.scope(adopted.project), id);
        assert_eq!(report(reports(&checked), id).conditions, [due]);
    }
    adopted.idle();
}

/// While another connection holds the database, the recovery waits holding no
/// worker: with a single worker, another project's job, a read of the records
/// and a decision about another operation of the same project all go on. Its
/// project's grant is kept: a job of the project that may touch its paths is
/// selected only once every adopted operation is done, so none waits at its
/// gate for the coordination the check's client holds meanwhile.
#[test]
fn a_stalled_recovery_holds_no_worker_and_keeps_only_its_projects_grant() {
    let mut adopted = Adopted::new(&["a.png", "b.png"], 1).writing("");
    let contender = held(&adopted.fx.db);
    let check = adopted.submit(check());
    until("its plan is deferred", || {
        matches!(adopted.engine.status(check).unwrap().write, Some(WriteView::Deferred { .. }))
    });
    let (other, finish) = adopted.occupy("other");
    finish.send(()).unwrap();
    assert_eq!(adopted.finished(other).state, JobState::Succeeded);
    let project = adopted.project.to_string();
    adopted.submission += 1;
    let granted = adopted.engine.submit(adopted.submission, &project, Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    // The first operation is owned by the check; the second is free, and its
    // decision is made beside it, refused by the records alone.
    let second = adopted.operations[1].0.as_str().to_owned();
    let keep = |id: &str| json!({ "action": "keep", "operation_id": id, "obligations": "0".repeat(32) });
    let first = adopted.operations[0].0.as_str().to_owned();
    let conflicting = adopted.submit_gated(keep(&first));
    let conflicting = adopted.finished(conflicting);
    let summary = job::summary(conflicting.result.as_ref().unwrap()).unwrap();
    assert_eq!(summary["in_progress"]["job"], json!(check));
    let deciding = adopted.submit_gated(keep(&second));
    until("the decision waits for the database alone", || {
        matches!(adopted.engine.status(deciding).unwrap().write, Some(WriteView::Deferred { .. }))
    });
    assert_eq!(phase(&adopted.fx.store(), &adopted.operations[0].0).0, Phase::Attention);
    assert_eq!(adopted.engine.status(granted).unwrap().state, JobState::Queued);
    assert_eq!(adopted.engine.status(check).unwrap().state, JobState::Running);

    contender.execute_batch("COMMIT").unwrap();
    assert_eq!(adopted.finished(check).state, JobState::Succeeded);
    assert_eq!(adopted.finished(granted).state, JobState::Succeeded);
    let decided = adopted.finished(deciding);
    assert!(matches!(&decided.state, JobState::Failed(why) if why.contains("the obligations changed")), "{decided:?}");
    assert!(adopted.restored(0));
    assert_eq!(adopted.item(0), (ItemState::Applied, true));
    adopted.idle();
}

/// An admitted restoration waits, holding no worker, for the claim of its
/// target that a reader of the project's storage excludes; a stop of the
/// check does not end that wait, as the restoration is already admitted.
#[test]
fn an_admitted_restoration_waits_for_the_claim_a_reader_excludes() {
    let mut adopted = Adopted::new(&["a.png"], 2).writing("");
    let finish = adopted.read();
    let check = adopted.submit(check());
    until("the restoration is admitted", || adopted.item(0) == (ItemState::Planned, true));
    until("it waits for its claim, no worker held", || {
        adopted.engine.status(check).unwrap().write.is_none() && adopted.engine.slots_in_use() == 1
    });
    adopted.engine.cancel(check).unwrap();
    assert!(!adopted.restored(0));
    finish.send(()).unwrap();
    // The stop is seen by the movement itself, which then moves nothing, and
    // the records say so.
    assert_eq!(adopted.finished(check).state, JobState::Cancelled);
    assert!(!adopted.restored(0));
    assert_eq!(adopted.item(0).0, ItemState::NotApplied);
    adopted.idle();
}

/// An issued restoration whose outcome cannot be recorded reports what it
/// established, and its records keep it possibly issued and protected: a
/// later check finds the outcome unknown and never moves anything again.
#[test]
fn an_unrecorded_restoration_reports_its_outcome_and_stays_protected() {
    let refusing = "CREATE TEMP TRIGGER refusing BEFORE UPDATE ON native_operation_items
         WHEN NEW.state = 'applied' BEGIN SELECT RAISE(ABORT, 'not recorded'); END;";
    let mut adopted = Adopted::new(&["a.png"], 2).writing(refusing);
    let job = adopted.submit(check());
    let checked = adopted.finished(job);
    assert!(matches!(&checked.state, JobState::Failed(why) if why.contains("not recorded whole")), "{checked:?}");
    let (id, target, _) = adopted.operations[0].clone();
    let conditions = &report(reports(&checked), &id).conditions;
    assert!(
        matches!(&conditions[..], [Condition::DatabaseFailure { failure: "persistent", detail, .. }]
            if detail.contains("Restore of item 0 established applied (restored to its live target)")),
        "{conditions:?}"
    );
    assert!(adopted.restored(0));
    assert_eq!(adopted.item(0), (ItemState::Planned, true));
    assert_eq!(pending_paths(&adopted.fx.store(), adopted.project), [target]);
    adopted.idle();

    // The worker that could not record is gone.
    drop(adopted.engine);
    let limits = Limits { affected_paths: 100, ..Limits::QUALIFICATION };
    adopted.engine = Arc::new(Engine::new(limits).unwrap());
    let mut adopted = adopted.writing("");
    adopted.submission = 0;
    let again = adopted.submit(check());
    let again = adopted.finished(again);
    assert!(matches!(
        &report(reports(&again), &id).conditions[..],
        [Condition::Uncertain { ordinal: 0, .. }]
    ));
    assert_eq!(adopted.item(0), (ItemState::Uncertain, true));
}

/// A retirement that ends while an issued restoration's outcome still waits
/// for the database accounts for it: the write is reported abandoned as the
/// recording of a physical outcome, every job settles, and the records keep
/// the restoration possibly issued and its target protected.
#[test]
fn a_retirement_accounts_for_an_outcome_the_database_never_took() {
    let mut adopted = Adopted::new(&["a.png"], 2).writing("");
    let finish = adopted.read();
    let check = adopted.submit(check());
    until("the restoration is admitted", || adopted.item(0) == (ItemState::Planned, true));
    // The database is held before the restoration may be issued.
    let contender = held(&adopted.fx.db);
    finish.send(()).unwrap();
    until("it is restored, its recording deferred", || {
        adopted.restored(0)
            && matches!(adopted.engine.status(check).unwrap().write, Some(WriteView::Deferred { .. }))
    });
    let retired = adopted.engine.join_by(Instant::now() + Duration::from_secs(1));
    assert!(retired.settled() && !retired.complete(), "{retired:?}");
    let [abandoned] = &retired.abandoned[..] else {
        panic!("{retired:?}");
    };
    let (id, target, _) = &adopted.operations[0];
    assert_eq!((abandoned.operation.as_deref(), abandoned.phase), (Some(id.as_str()), "legacy_record"));
    assert!(abandoned.outcome && !abandoned.uncertain, "{abandoned:?}");
    contender.execute_batch("COMMIT").unwrap();
    assert_eq!(adopted.item(0), (ItemState::Planned, true));
    assert_eq!(pending_paths(&adopted.fx.store(), adopted.project), [target.clone()]);
}

/// Whichever of a recovery's writes loses its confirmation (the plan, the
/// admission, the recording or the concluding plan), a further attempt
/// recognizes the commit it was: the restoration is issued once and recorded
/// as it was.
#[test]
fn a_recovery_recognizes_each_of_its_own_commits() {
    for lost in 0..4 {
        let mut adopted = Adopted::new(&["a.png"], 2);
        let mut store = Store::open_writer(&adopted.fx.db, &adopted.generation).unwrap();
        let mut confirmations = vec![false; lost];
        confirmations.push(true);
        store.lose_confirmations(&confirmations);
        adopted.engine.start_writer_with(store).unwrap();
        let job = adopted.submit(check());
        let checked = adopted.finished(job);
        assert_eq!(checked.state, JobState::Succeeded, "{lost}: {checked:?}");
        let stats = adopted.engine.writer_stats().unwrap();
        assert_eq!((stats.reopens, stats.committed), (1, 4), "{lost}: {stats:?}");
        assert_eq!(adopted.item(0), (ItemState::Applied, true), "{lost}");
        assert!(adopted.restored(0));
        let store = adopted.fx.store();
        let id = &adopted.operations[0].0;
        assert_eq!(report(reports(&checked), id).conditions, [due(&store, &adopted.fx.scope(adopted.project), id)]);
        adopted.idle();
    }
}

/// The explicit disposal of a confirmed copy runs in the requesting job, which
/// hands over: it removes exactly that copy, and a confirmation of another
/// one is refused without touching anything.
#[test]
fn an_explicit_disposal_removes_the_confirmed_copy_alone() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    let group = fx.group(project, "watermark", None, BEFORE);
    let copies: Vec<String> = (1u8..=2).map(|n| format!("{WATERMARK}/{}", staged(n, "0.output"))).collect();
    for (copy, target) in copies.iter().zip(["a.png", "b.png"]) {
        fx.file(project, copy, "abc");
        let reason = "watermark-public-created-unclaimed";
        let paths = (Some(target), Some(target));
        fx.evidence(project, &group, "stage-output", reason, copy, paths, Some(3), Ident::Of(copy), "recovery-critical", "present");
    }
    let mut adopted = Adopted::over(fx, project, vec![(operation_id(&group), "a.png".to_owned(), copies[0].clone())], 2).writing("");
    let stage = |copy: &str| copy.rsplit('/').next().unwrap().to_owned();
    let dispose = |stage: String| {
        json!({
            "action": "dispose", "operation_id": operation_id(&group).as_str(), "ordinal": 0,
            "path": "a.png", "stage": stage,
        })
    };
    let another = adopted.submit(dispose(stage(&copies[1])));
    let refused = adopted.finished(another);
    assert_eq!(job::summary(refused.result.as_ref().unwrap()).unwrap()["status"], "refused");
    assert!(matches!(&refused.state, JobState::Failed(why) if why.contains("another copy")));
    let confirmed = adopted.submit(dispose(stage(&copies[0])));
    let disposed = adopted.finished(confirmed);
    assert_eq!(disposed.state, JobState::Succeeded, "{disposed:?}");
    assert_eq!(
        job::summary(disposed.result.as_ref().unwrap()).unwrap(),
        json!({ "status": "disposal", "conditions": [], "conditions_omitted": 0 })
    );
    assert_eq!(adopted.fx.read(project, &copies[0]), None);
    assert_eq!(adopted.fx.read(project, &copies[1]).as_deref(), Some("abc"));
    let items = adopted.fx.store().items(&operation_id(&group)).unwrap();
    assert_eq!(items[0].stage_name, None);
    assert!(items[1].stage_length.is_some());
    adopted.idle();
}

/// A legacy Keep relinquishes exactly the obligations it was confirmed for,
/// as its own write finds them: changed while that write waited, nothing is
/// relinquished.
#[test]
fn a_legacy_keep_relinquishes_only_what_its_own_write_still_finds() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    let group = fx.group(project, "watermark", None, BEFORE);
    let copy = format!("{WATERMARK}/{}", staged(1, "0.output"));
    fx.file(project, &copy, "abc");
    let paths = (Some("a.png"), Some("a.png"));
    let reason = "watermark-public-created-unclaimed";
    fx.evidence(project, &group, "stage-output", reason, &copy, paths, Some(3), Ident::Of(&copy), "recovery-critical", "present");
    let id = operation_id(&group);
    let mut adopted = Adopted::over(fx, project, vec![(id.clone(), "a.png".to_owned(), copy)], 2).writing("");
    let digest = {
        let store = adopted.fx.store();
        let record = store.operation(&id).unwrap().unwrap();
        let named = keepable(&store, &id).unwrap();
        assert!(!named.is_empty());
        job::obligations_digest(store.generation(), &record, job::Decision::Keep, &named)
    };
    let keep = json!({ "action": "keep", "operation_id": id.as_str(), "obligations": digest });
    let contender = held(&adopted.fx.db);
    let waiting = adopted.submit(keep.clone());
    until("the keep is deferred", || {
        matches!(adopted.engine.status(waiting).unwrap().write, Some(WriteView::Deferred { .. }))
    });
    let name = |stage: &str| {
        format!("UPDATE native_operation_items SET stage_name = {stage}, stage_length = {}", if stage == "NULL" { "NULL" } else { "3" })
    };
    contender.execute_batch(&name("NULL")).unwrap();
    contender.execute_batch("COMMIT").unwrap();
    let stale = adopted.finished(waiting);
    assert!(matches!(&stale.state, JobState::Failed(why) if why.contains("the obligations changed")), "{stale:?}");
    assert_eq!(phase(&adopted.fx.store(), &id), (Phase::Attention, None));

    let recorded = staged(1, "0.output");
    adopted.fx.conn.execute_batch(&name(&format!("'{recorded}'"))).unwrap();
    let kept = adopted.submit(keep);
    assert_eq!(adopted.finished(kept).state, JobState::Succeeded);
    assert_eq!(phase(&adopted.fx.store(), &id), (Phase::Settled, Some("kept".to_owned())));
    adopted.idle();
}
