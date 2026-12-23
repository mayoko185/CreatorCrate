//! The session's automatic recovery of adopted operations (K4) over a real
//! engine, write owner, read service and project storage: nothing here
//! submits a check.

use super::*;
use crate::persistence::PersistenceError;
use crate::reads::Reads;
use crate::recovery::automatic::Automatic;
use crate::recovery::automatic::tests::Driven;

/// One project of a [`Session`]: an operation with one staged original to
/// restore, and one with a staged copy to remove, which then settles whole.
struct Project {
    id: i64,
    restored: (OperationId, String, String),
    removed: (OperationId, String),
}

struct Session {
    adopted: Adopted,
    reads: Arc<Reads>,
    projects: Vec<Project>,
}

fn owner(project: i64) -> String {
    format!("{project:064x}")
}

impl Session {
    /// `projects` projects, each with its directory's ownership established,
    /// adopted by a session whose write owner's connection first runs `sql`.
    fn new(projects: usize, threads: usize, sql: &str) -> Session {
        let mut fx = Fixture::new();
        let projects: Vec<Project> = (0..projects).map(|n| Session::project(&mut fx, n)).collect();
        let first = &projects[0];
        let operations = projects.iter().map(|project| project.restored.clone()).collect();
        let adopted = Adopted::over(fx, first.id, operations, threads).writing(sql);
        let reads = Reads::start(&adopted.fx.db, &adopted.generation, Arc::clone(adopted.engine.resources())).unwrap();
        Session { adopted, reads: Arc::new(reads), projects }
    }

    fn project(fx: &mut Fixture, n: usize) -> Project {
        let id = fx.project(&format!("p{n}"));
        fx.conn.execute("UPDATE projects SET project_dir = CAST(id AS TEXT) WHERE id = ?1", [id]).unwrap();
        fx.conn
            .execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'bound')", params![id, owner(id)])
            .unwrap();
        fx.file(id, ".creatorcrate-owner", &format!("creatorcrate-owner/1 {}\n", owner(id)));
        let group = fx.group(id, "watermark", None, BEFORE);
        let copy = format!("{WATERMARK}/{}", staged(1, "0.original"));
        fx.file(id, &copy, "a.png");
        let evidence = |fx: &mut Fixture, group: &str, role: &str, reason: &str, copy: &str, paths: (Option<&str>, Option<&str>), lifecycle: &str| {
            fx.evidence(id, group, role, reason, copy, paths, Some(5), Ident::Of(copy), lifecycle, "present");
        };
        evidence(fx, &group, "staged-original", "watermark-restoration-failed", &copy, (Some("a.png"), None), "recovery-critical");
        let restored = (operation_id(&group), "a.png".to_owned(), copy);
        let group = fx.group(id, "watermark", None, BEFORE);
        let copy = format!("{WATERMARK}/{}", staged(2, "0.output"));
        fx.file(id, &copy, "other");
        evidence(fx, &group, "stage-output", "watermark-committed", &copy, (Some("b.png"), Some("b.png")), "dispensable");
        Project { id, restored, removed: (operation_id(&group), copy) }
    }

    fn driven(&self) -> Driven {
        Driven::new(&self.adopted.engine, &self.reads, &self.adopted.composition)
    }

    fn root(&self, project: usize) -> PathBuf {
        self.adopted.fx.root_path(self.projects[project].id)
    }

    /// Whether everything that needs nobody is done and recorded: the
    /// original is back, its scan due, and the other operation settled.
    fn done(&self, project: usize) -> bool {
        let Project { id, restored: (restored, target, copy), removed: (removed, stage) } = &self.projects[project];
        let store = self.adopted.fx.store();
        self.adopted.item(project) == (ItemState::Applied, true)
            && phase(&store, restored).0 == Phase::Attention
            && phase(&store, removed) == (Phase::Settled, Some(RESOLVED.to_owned()))
            && self.adopted.fx.read(*id, target).is_some()
            && [copy, stage].iter().all(|staged| self.adopted.fx.read(*id, staged).is_none())
    }

    /// Every native record as it stands.
    fn records(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for (table, order) in [("native_operations", "operation_id"), ("native_operation_items", "operation_id, ordinal")] {
            let mut statement = self.adopted.fx.conn.prepare(&format!("SELECT * FROM {table} ORDER BY {order}")).unwrap();
            let columns = statement.column_count();
            let read = statement
                .query_map([], |row| (0..columns).map(|at| row.get::<_, rusqlite::types::Value>(at)).collect::<Result<Vec<_>, _>>())
                .unwrap();
            rows.extend(read.map(|row| format!("{:?}", row.unwrap())));
        }
        rows
    }

    /// A project job of `project` runs to its end.
    fn runs(&mut self, project: usize) {
        let (job, finish) = self.adopted.occupy(&self.projects[project].id.to_string());
        finish.send(()).unwrap();
        assert_eq!(self.adopted.finished(job).state, JobState::Succeeded);
    }

    /// Once its jobs have ended, nothing of the session holds anything.
    fn idle(&self) {
        until("every job ends", || self.adopted.engine.summary().running == 0);
        self.adopted.idle();
        assert_eq!(self.adopted.engine.slots_in_use(), 0);
    }
}

/// K4-1 to K4-5: storage is away, another project and another job of the same
/// project go on, nothing of the records changes, and once it is back the
/// recovery is taken up and recorded with nobody asking for it.
#[test]
fn storage_that_returns_is_recovered_without_a_client() {
    let mut session = Session::new(2, 2, "");
    let away = session.adopted.fx.scratch.path.join("away");
    std::fs::rename(session.root(0), &away).unwrap();
    let before = session.records();
    let mut driven = session.driven();
    driven.until("the other project is recovered", || session.done(1));
    session.runs(0);
    driven.rest(5);
    // Another operation of the same project, on its records alone.
    let keep = json!({ "action": "keep", "operation_id": session.projects[0].removed.0.as_str(), "obligations": "0".repeat(32) });
    let decided = session.adopted.submit_gated(keep);
    let decided = session.adopted.finished(decided);
    assert!(matches!(&decided.state, JobState::Failed(why) if why.contains("the obligations changed")), "{decided:?}");
    let own = |rows: Vec<String>| -> Vec<String> {
        let ids = [&session.projects[0].restored.0, &session.projects[0].removed.0].map(|id| id.as_str().to_owned());
        rows.into_iter().filter(|row| ids.iter().any(|id| row.contains(id.as_str()))).collect()
    };
    assert_eq!(own(session.records()), own(before), "an outage changes no record");
    assert_eq!(driven.entered(), [(session.projects[1].id, 2)], "nothing of it is entered while it is away");
    assert_eq!(driven.lines().iter().filter(|line| line.contains("does not answer")).count(), 1, "{:?}", driven.lines());
    session.idle();

    std::fs::rename(&away, session.root(0)).unwrap();
    driven.later(Duration::from_secs(60));
    driven.until("it is recovered once it is back", || session.done(0));
    driven.rest(3);
    assert_eq!(driven.entered().len(), 2, "and left alone from then on");
    session.idle();
}

/// Storage that denies access is no evidence of what it holds: nothing is
/// given up for it, whichever entry denies.
#[test]
fn storage_that_denies_access_is_not_taken_for_evidence() {
    use std::os::unix::fs::PermissionsExt as _;
    let session = Session::new(1, 2, "");
    let staging = session.root(0).join(WATERMARK);
    let allow = |mode| std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(mode)).unwrap();
    allow(0o000);
    let before = session.records();
    let mut driven = session.driven();
    driven.rest(3);
    assert!(driven.entered().len() >= 3, "tried again: {:?}", driven.entered());
    assert_eq!(session.records(), before);
    // Listed, but what it holds cannot be opened.
    allow(0o600);
    driven.rest(2);
    assert_eq!(session.records(), before);
    allow(0o700);
    driven.later(Duration::from_secs(600));
    driven.until("it is recovered", || session.done(0));
    session.idle();
}

/// K4-6: a directory that is not proven the project's own is never entered,
/// and is again once it is.
#[test]
fn a_directory_not_proven_its_projects_own_is_left_alone() {
    let session = Session::new(1, 2, "");
    let marker = session.root(0).join(".creatorcrate-owner");
    let own = std::fs::read_to_string(&marker).unwrap();
    let before = session.records();
    let mut driven = session.driven();
    std::fs::write(&marker, format!("creatorcrate-owner/1 {}\n", owner(99))).unwrap();
    driven.rest(4);
    std::fs::remove_file(&marker).unwrap();
    driven.rest(4);
    assert!(driven.entered().is_empty());
    assert_eq!(session.records(), before);
    session.adopted.fx.conn.execute("UPDATE projects SET archived_at = '2026-01-01'", []).unwrap();
    std::fs::write(&marker, own).unwrap();
    driven.rest(4);
    assert!(driven.entered().is_empty(), "nothing is recovered of an archived project");
    session.adopted.fx.conn.execute("UPDATE projects SET archived_at = NULL", []).unwrap();
    driven.later(Duration::from_secs(600));
    driven.until("it is recovered", || session.done(0));
}

/// K4-6: a record that contradicts what recovery must record is attempted
/// once. The restoration was issued then, is never issued again and stays
/// protected, however often the records are looked at.
#[test]
fn what_cannot_be_recorded_is_not_attempted_again() {
    let refusing = "CREATE TEMP TRIGGER refusing BEFORE UPDATE ON native_operation_items
         WHEN NEW.state = 'applied' BEGIN SELECT RAISE(ABORT, 'not recorded'); END;";
    let session = Session::new(1, 2, refusing);
    let mut driven = session.driven();
    driven.rest(1);
    let entered = driven.entered().len();
    let after = session.records();
    assert_eq!(session.adopted.item(0), (ItemState::Planned, true));
    driven.rest(6);
    assert_eq!((driven.entered().len(), session.records()), (entered, after), "{:?}", driven.lines());
    assert!(driven.lines().iter().any(|line| line.contains("1 are contradicted")), "{:?}", driven.lines());
    assert_eq!(pending_paths(&session.adopted.fx.store(), session.projects[0].id), ["a.png"]);

    // The interrupted restoration is found by a later session, its outcome
    // unknown: it is recorded so once, and never replayed.
    let Session { adopted, reads, projects } = session;
    reads.join();
    let Adopted { fx, project, generation, composition, engine, operations, .. } = adopted;
    drop(engine);
    let engine = Arc::new(Engine::new(Limits { affected_paths: 100, ..Limits::QUALIFICATION }).unwrap());
    let adopted = Adopted { fx, project, generation, composition, engine, submission: 0, operations }.writing("");
    let reads = Reads::start(&adopted.fx.db, &adopted.generation, Arc::clone(adopted.engine.resources())).unwrap();
    let session = Session { adopted, reads: Arc::new(reads), projects };
    let mut driven = session.driven();
    driven.rest(6);
    assert_eq!(driven.entered(), [(session.projects[0].id, 1)]);
    assert_eq!(session.adopted.item(0), (ItemState::Uncertain, true));
    session.idle();
}

/// K4-7: an operation another job owns is left to it, the others of its
/// project are recovered meanwhile, and it follows once it is given up.
#[test]
fn an_owned_operation_is_taken_up_once_it_is_given_up() {
    let mut session = Session::new(1, 2, "");
    let (owned_tx, owned) = channel();
    let (release, released) = channel::<()>();
    let (generation, id) = (session.adopted.generation.clone(), session.projects[0].restored.0.clone());
    session.adopted.submission += 1;
    let holder = Work::Test(Box::new(move |execution| {
        let _owned = execution.own(&generation, id.as_str()).unwrap();
        owned_tx.send(()).unwrap();
        let _ = released.recv();
        Ok(())
    }));
    // Of another project, so only the ownership is in the way.
    session.adopted.engine.submit(session.adopted.submission, "elsewhere", holder).unwrap();
    owned.recv_timeout(WAIT).unwrap();
    let mut driven = session.driven();
    let removed = session.projects[0].removed.0.clone();
    driven.until("the other operation settles", || phase(&session.adopted.fx.store(), &removed).0 == Phase::Settled);
    driven.rest(3);
    assert_eq!(session.adopted.item(0), (ItemState::NotApplied, false));
    release.send(()).unwrap();
    driven.later(Duration::from_secs(60));
    driven.until("it is recovered", || session.done(0));
    session.idle();
}

/// K4-7: a job holding the project's grant is neither waited for nor held up;
/// other projects go on.
#[test]
fn a_projects_running_job_is_never_waited_behind() {
    let mut session = Session::new(2, 2, "");
    let (job, finish) = session.adopted.occupy(&session.projects[0].id.to_string());
    let mut driven = session.driven();
    driven.until("the other project is recovered", || session.done(1));
    driven.rest(3);
    assert_eq!(driven.entered(), [(session.projects[1].id, 2)]);
    assert!(session.adopted.engine.owned_operations(&session.adopted.generation).is_empty());
    finish.send(()).unwrap();
    session.adopted.finished(job);
    driven.later(Duration::from_secs(60));
    driven.until("it is recovered", || session.done(0));
    session.idle();
}

/// K4-7: while another connection holds the database, the attempt waits with
/// the write owner, holding no worker and no grant: with a single worker, jobs
/// of the same project and of others run. It then goes on by itself.
#[test]
fn a_contended_database_is_waited_for_without_a_worker_or_grant() {
    let mut session = Session::new(2, 1, "");
    let contender = held(&session.adopted.fx.db);
    let mut driven = session.driven();
    let engine = Arc::clone(&session.adopted.engine);
    driven.until("both attempts wait for the database", || engine.summary().writing == 2);
    session.runs(0);
    session.runs(1);
    assert_eq!(session.adopted.item(0), (ItemState::NotApplied, false));
    contender.execute_batch("COMMIT").unwrap();
    driven.until("both are recovered", || session.done(0) && session.done(1));
    assert_eq!(driven.entered().len(), 2);
    driven.rest(1);
    session.idle();
}

/// K4-7: with every protected unit in use nothing is entered and nothing
/// waits; the attempt follows once one is free. A full waiting queue is no
/// obstacle, and none of its places is taken.
#[test]
fn capacity_in_use_defers_an_attempt_that_takes_no_queue_place() {
    use crate::jobs::Class;
    let mut session = Session::new(1, 2, "");
    let engine = Arc::clone(&session.adopted.engine);
    let protected = engine.resources().capacities().get(Resource::Continuations).protected;
    let taken = engine.resources().reserve(Class::Protected, &[(Resource::Continuations, protected)]).unwrap();
    let mut driven = session.driven();
    driven.rest(3);
    assert!(driven.entered().is_empty());
    assert_eq!(engine.summary().running, 0);
    drop(taken);

    let (_, first) = session.adopted.occupy("x");
    let waiting = Limits::QUALIFICATION.waiting_jobs;
    for _ in 0..waiting {
        session.adopted.submission += 1;
        engine.submit(session.adopted.submission, "x", Work::Test(Box::new(|_| Ok(())))).unwrap();
    }
    driven.later(Duration::from_secs(60));
    driven.until("it is recovered", || session.done(0));
    assert_eq!(engine.summary().queued, waiting);
    first.send(()).unwrap();
    until("the queue empties", || engine.summary().queued == 0 && engine.summary().running == 0);
    driven.rest(1);
    session.idle();
}

/// A Restore must be the session's only job. Work in the background gives way
/// at its next safe boundary, leaves its records accurate, and is taken up
/// again; none is entered while new work is excluded.
#[test]
fn background_work_gives_way_and_is_taken_up_again() {
    let mut session = Session::new(1, 2, "");
    let engine = Arc::clone(&session.adopted.engine);
    let finish = session.adopted.read();
    let mut driven = session.driven();
    driven.until("the restoration is admitted", || session.adopted.item(0) == (ItemState::Planned, true));
    assert!(!engine.background_yielded_by(Instant::now()));
    // Admitted already, it waits for its claim whatever asks it to stop.
    finish.send(()).unwrap();
    assert!(engine.background_yielded_by(Instant::now() + WAIT));
    assert_eq!(engine.summary().running, 0);
    assert_eq!(session.adopted.item(0).0, ItemState::NotApplied);
    engine.exclude_but("backup");
    driven.rest(3);
    assert_eq!(driven.entered().len(), 1, "nothing enters while work is excluded");
    engine.end_exclusion();
    driven.later(Duration::from_secs(60));
    driven.until("it is taken up again", || session.done(0));
    session.idle();
}

/// What a user decides is not refused for the session's own recovery of the
/// same operation, which stops for it; a recovery that cannot stop is answered
/// as any other owner, after a bounded wait.
#[test]
fn a_users_decision_is_not_refused_for_the_sessions_own_recovery() {
    let mut session = Session::new(1, 2, "");
    let engine = Arc::clone(&session.adopted.engine);
    let contender = held(&session.adopted.fx.db);
    let mut driven = session.driven();
    driven.until("the attempt waits for the database", || engine.summary().writing == 1);
    let owned = |session: &Session| {
        let owned = session.adopted.engine.owned_operations(&session.adopted.generation);
        [&session.projects[0].restored.0, &session.projects[0].removed.0].into_iter().find(|id| owned.contains(id.as_str())).cloned()
    };
    let id = owned(&session).unwrap();
    let keep = |id: &OperationId| json!({ "action": "keep", "operation_id": id.as_str(), "obligations": "0".repeat(32) });
    let summary = |job: &Snapshot| job::summary(job.result.as_ref().unwrap()).unwrap();
    let decided = session.adopted.submit_gated(keep(&id));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(engine.status(decided).unwrap().state, JobState::Running, "it waits, not refused");
    contender.execute_batch("COMMIT").unwrap();
    let decided = session.adopted.finished(decided);
    assert!(summary(&decided).get("in_progress").is_none(), "{decided:?}");
    assert!(matches!(&decided.state, JobState::Failed(why) if why.contains("the obligations changed")), "{decided:?}");

    // Admitted already, a restoration waits for its claim whatever asks it.
    until("the attempt has stopped", || engine.summary().running == 0);
    let finish = session.adopted.read();
    driven.later(Duration::from_secs(60));
    driven.until("the restoration is admitted", || session.adopted.item(0) == (ItemState::Planned, true));
    let began = Instant::now();
    let refused = session.adopted.submit_gated(keep(&session.projects[0].restored.0));
    let refused = session.adopted.finished(refused);
    assert!(summary(&refused).get("in_progress").is_some(), "{refused:?}");
    assert!(began.elapsed() < Duration::from_secs(5));
    finish.send(()).unwrap();
    until("everything ends", || engine.summary().running == 0);
    driven.later(Duration::from_secs(60));
    driven.until("it is recovered", || session.done(0));
    session.idle();
}

/// K4-8 to K4-10: the running schedule recovers on its own, ends within its
/// session's retirement, enters nothing after it and leaves nothing held;
/// a later session finds what is left.
#[test]
fn the_schedule_ends_with_its_session_and_a_later_one_goes_on() {
    let session = Session::new(2, 2, "");
    let away = session.adopted.fx.scratch.path.join("away");
    std::fs::rename(session.root(0), &away).unwrap();
    let start = |session: &Session| {
        Automatic::start(&session.adopted.engine, Arc::clone(&session.reads), Arc::clone(&session.adopted.composition)).unwrap()
    };
    let mut automatic = start(&session);
    until("the other project is recovered", || session.done(1));
    let retired = session.adopted.engine.join_by(Instant::now() + Duration::from_secs(5));
    assert!(retired.complete(), "{retired:?}");
    std::fs::rename(&away, session.root(0)).unwrap();
    assert!(automatic.end_by(Instant::now() + Duration::from_secs(5)));
    assert_eq!(session.adopted.item(0), (ItemState::NotApplied, false));
    assert_eq!(Arc::strong_count(&session.adopted.engine), 1, "nothing keeps the engine");
    session.idle();
    session.reads.join();
    assert!(session.reads.closed_cleanly());

    let Session { adopted, projects, .. } = session;
    let Adopted { fx, project, generation, composition, engine, operations, .. } = adopted;
    drop(engine);
    let engine = Arc::new(Engine::new(Limits { affected_paths: 100, ..Limits::QUALIFICATION }).unwrap());
    let adopted = Adopted { fx, project, generation, composition, engine, submission: 0, operations }.writing("");
    let reads = Reads::start(&adopted.fx.db, &adopted.generation, Arc::clone(adopted.engine.resources())).unwrap();
    let session = Session { adopted, reads: Arc::new(reads), projects };
    let mut automatic = start(&session);
    until("the later session recovers it", || session.done(0));
    assert!(automatic.end_by(Instant::now() + Duration::from_secs(5)));
}

/// K4-10: a retirement that finds a restoration issued and its recording
/// waiting accounts for it, as for a check's.
#[test]
fn a_retirement_during_an_attempt_accounts_for_what_it_issued() {
    let mut session = Session::new(1, 2, "");
    let finish = session.adopted.read();
    let mut driven = session.driven();
    driven.until("the restoration is admitted", || session.adopted.item(0) == (ItemState::Planned, true));
    let contender = held(&session.adopted.fx.db);
    finish.send(()).unwrap();
    let engine = Arc::clone(&session.adopted.engine);
    until("it is restored, its recording waiting", || session.adopted.restored(0) && engine.summary().writing == 1);
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        contender.execute_batch("COMMIT").unwrap();
    });
    // Within the drain, the known outcome is still recorded.
    let retired = engine.join_by(Instant::now() + Duration::from_secs(8));
    release.join().unwrap();
    assert!(retired.complete(), "{retired:?}");
    assert_eq!(session.adopted.item(0), (ItemState::Applied, true));
    assert!(!driven.turn(), "the schedule is over");
    session.idle();
}

/// A record of another generation is looked at, never entered.
#[test]
fn records_of_another_generation_are_not_entered() -> Result<(), PersistenceError> {
    let session = Session::new(1, 2, "");
    let store = session.adopted.fx.store();
    session.adopted.fx.conn.execute("UPDATE native_operations SET generation = ?1", ["f".repeat(32)])?;
    let page = store.obligations(ROOT_LABEL, crate::persistence::obligations::Position::START, 64)?;
    assert!(page.obligations.is_empty() && page.next.is_none());
    let mut driven = session.driven();
    driven.rest(3);
    assert!(driven.entered().is_empty());
    Ok(())
}
