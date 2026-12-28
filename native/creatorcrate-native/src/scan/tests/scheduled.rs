//! The application's own scans, as their requests ask for them and as jobs.

use super::*;
use crate::archive::tests::waiting_token;
use crate::jobs::AdmissionError;
use crate::persistence::settings::ScanTiming;
use crate::scan::scheduled::{Asking, GENERATION_CHANGED, KIND as SCHEDULED, PROCEED, READ, Request, SCHEDULE_GRANT, SCHEDULE_KIND, SUBMIT, Scheduling};

const COMPLETED: &str = "auto_scan.last_completed_at";
const NEXT: &str = "auto_scan.next_scheduled_at";
const INSTANT: &str = "2026-01-01T00:15:00.000Z";

fn meta(db: &Db, key: &str) -> Option<String> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'"))
}

fn scheduled(project: i64, generation: &str) -> Asked {
    Asked { log: "diagnostic", scheduled: Some(generation.to_owned()), ..asked(project) }
}

fn parsed(kind: &str, request: &Value) -> Result<Request, String> {
    Request::parse(kind, request.to_string().as_bytes()).map_err(|(code, message)| {
        assert_eq!(code, "malformed_message");
        message
    })
}

#[test]
fn a_request_is_one_of_three_operations_and_nothing_more() {
    let read = json!({ "type": READ, "id": 1, "operation": "eligible_projects", "generation": GENERATION });
    let project = json!({ "type": SUBMIT, "id": 1, "submission": 1, "operation": "project", "generation": GENERATION, "project": "20" });
    let schedule = json!({ "type": SUBMIT, "id": 1, "submission": 1, "operation": "schedule", "generation": GENERATION, "next_scheduled_at": INSTANT });
    let proceed = json!({ "type": PROCEED, "id": 1, "job_id": 1, "owner": "1", "token": "t", "offset": 0, "proceed": true, "operation": "project", "generation": GENERATION });
    assert!(matches!(parsed(READ, &read).unwrap().asking, Asking::EligibleProjects));
    assert!(matches!(
        parsed(SUBMIT, &project).unwrap().asking,
        Asking::Project(Asked { project: 20, log: "diagnostic", request: None, scheduled: Some(generation) }) if generation == GENERATION
    ));
    assert!(matches!(parsed(SUBMIT, &schedule).unwrap().asking, Asking::Schedule(timing) if timing == ScanTiming { last_completed: None, next_scheduled: Some(Some(INSTANT.into())) }));
    assert!(matches!(parsed(PROCEED, &proceed).unwrap().asking, Asking::Proceed("project")));

    let requests = [(READ, &read), (SUBMIT, &project), (SUBMIT, &schedule), (PROCEED, &proceed)];
    for (kind, request) in requests {
        let with = |name: &str, value: Value| {
            let mut other = request.clone();
            other[name] = value;
            parsed(kind, &other).unwrap_err()
        };
        // No path, statement, setting, kind of record or reconciliation.
        for (name, value) in [
            ("path", json!("p")),
            ("sql", json!("SELECT 1")),
            ("key", json!("preview.default_category")),
            ("preview.default_category", json!("x")),
            ("kind", json!("activity")),
            ("log", json!("activity")),
            ("request_job", json!(1)),
            ("specification", json!({ "bytes": 1 })),
            ("data", json!("{}")),
            ("subject", json!("project:1")),
        ] {
            assert!(with(name, value).contains("takes no"), "{kind} {name}");
        }
        for generation in [Value::Null, json!(1), json!(""), json!("0".repeat(31)), json!("A".repeat(32)), json!("0".repeat(33))] {
            assert!(with("generation", generation).contains("\"generation\""), "{kind}");
        }
        let mut without = request.clone();
        without.as_object_mut().unwrap().remove("generation");
        assert!(parsed(kind, &without).unwrap_err().contains("\"generation\""));
        for operation in [Value::Null, json!(""), json!("reconcile"), json!("Project"), json!("claim"), json!("append")] {
            assert!(with("operation", operation).contains("operation"), "{kind}");
        }
    }
    // An operation belongs to its own request alone.
    for (kind, operation) in [(READ, "project"), (READ, "schedule"), (SUBMIT, "eligible_projects"), (PROCEED, "eligible_projects")] {
        assert!(parsed(kind, &json!({ "operation": operation, "generation": GENERATION })).unwrap_err().contains("has no operation"));
    }
    for project in [json!(20), json!("0"), json!("-1"), json!("020"), json!("p"), json!("9007199254740992"), Value::Null] {
        let request = json!({ "operation": "project", "generation": GENERATION, "project": project });
        assert!(parsed(SUBMIT, &request).unwrap_err().contains("project id"), "{request}");
    }
    assert!(parsed(SUBMIT, &json!({ "operation": "schedule", "generation": GENERATION })).unwrap_err().contains("nothing to record"));
    for instant in [json!("2026-01-01"), json!("2026-02-30T00:00:00.000Z"), json!("2026-01-01T00:15:00Z"), json!("2026-01-01T00:15:00.000+01:00"), json!(1), json!("")] {
        let request = json!({ "operation": "schedule", "generation": GENERATION, "last_completed_at": instant });
        assert!(parsed(SUBMIT, &request).unwrap_err().contains("last_completed_at"), "{request}");
    }
}

#[test]
fn an_own_scan_is_a_scan_like_any_other_of_its_database_alone() {
    let fx = Fixture::new();
    fx.file("a.png", b"a");
    let id = fx.submit(scheduled(PROJECT, GENERATION), None);
    let (job, told) = fx.told(id);
    assert_eq!((job.kind, &job.state), (SCHEDULED, &JobState::Succeeded));
    assert_eq!(counts(&told), (1, 0, 0, 1), "{told}");
    let logged: (String, String, i64) = fx
        .db
        .conn()
        .query_row("SELECT event, kind, project_id FROM application_logs ORDER BY id DESC LIMIT 1", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap();
    assert_eq!(logged, ("project.scan.completed".into(), "diagnostic".into(), PROJECT));

    // Another database's: nothing is read of the project, and nothing written.
    fx.file("b.png", b"b");
    let id = fx.submit(scheduled(PROJECT, &"0".repeat(32)), None);
    let (job, told) = fx.told(id);
    assert!(matches!(job.state, JobState::Failed(_)), "{:?}", job.state);
    assert_eq!((&told["outcome"], &told["code"]), (&json!("failed"), &json!(GENERATION_CHANGED)));
    assert_eq!(fx.paths(true), ["a.png"]);
    fx.idle();
}

#[test]
fn an_own_scan_is_made_only_where_the_project_has_none() {
    let fx = Fixture::new();
    fx.project(21, "q");
    let work = |project: i64| Work::Continuation(Box::new(Scanning::new(Arc::clone(&fx.composition), scheduled(project, GENERATION))));
    let next = || {
        fx.submissions.set(fx.submissions.get() + 1);
        fx.submissions.get()
    };
    let alone = |project: i64, submission: u64| fx.engine.submit_gated_alone(submission, &grant(project), work(project));
    let (before, held, release) = held_scan();
    let first = fx.submit(asked(PROJECT), Some(before));
    held.recv().unwrap();
    // Running, whoever asked for it: none is made, and its number stays free.
    let number = next();
    assert!(matches!(alone(PROJECT, number), Err(AdmissionError::Occupied)));
    let other = alone(21, number).unwrap();
    // One waiting at its gate is as good as one running.
    assert!(matches!(alone(21, next()), Err(AdmissionError::Occupied)));
    // What a person or a recovery asks for is queued all the same.
    let second = fx.submit(asked(PROJECT), None);
    fx.engine.abandon(other.id).unwrap();
    release.send(()).unwrap();
    fx.told(first);
    fx.told(second);
    // Once they ended, one is made again.
    let last = alone(PROJECT, next()).unwrap();
    fx.engine.abandon(last.id).unwrap();
    assert!(matches!(alone(PROJECT, 1), Err(AdmissionError::Duplicate)));
    fx.idle();
}

#[test]
fn the_timing_records_two_settings_of_its_database_alone() {
    let fx = Fixture::new();
    fx.sql("INSERT INTO app_meta (key, value) VALUES ('preview.default_category', 'krz')");
    let everything = || {
        let conn = fx.db.conn();
        let mut statement = conn.prepare("SELECT key || '=' || value FROM app_meta WHERE key NOT LIKE 'auto_scan.%' ORDER BY key").unwrap();
        statement.query_map([], |row| row.get::<_, String>(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
    };
    let others = everything();
    let record = |generation: &str, timing: ScanTiming| {
        fx.submissions.set(fx.submissions.get() + 1);
        let work = Scheduling::new(Arc::clone(&fx.composition), generation.to_owned(), timing);
        let id = fx.engine.submit_gated(fx.submissions.get(), SCHEDULE_GRANT, Work::Continuation(Box::new(work))).unwrap().id;
        fx.engine.proceed(id, &waiting_token(&fx.engine, id), None, 0, &[], true).unwrap();
        let job = terminal(&fx.engine, id);
        assert_eq!(job.kind, SCHEDULE_KIND);
        let told = crate::scan::scheduled::summary(job.result.as_ref().unwrap()).unwrap()[SCHEDULE_KIND].clone();
        fx.engine.release(id).unwrap();
        told
    };
    let some = |text: &str| Some(Some(text.to_owned()));
    let committed = json!({ "outcome": "committed", "refusal": null, "failure": null });
    assert_eq!(record(GENERATION, ScanTiming { last_completed: None, next_scheduled: some(INSTANT) }), committed);
    assert_eq!((meta(&fx.db, COMPLETED), meta(&fx.db, NEXT).as_deref()), (None, Some(INSTANT)));
    let later = "2026-01-02T00:00:00.000Z";
    assert_eq!(record(GENERATION, ScanTiming { last_completed: some(INSTANT), next_scheduled: some(later) }), committed);
    assert_eq!((meta(&fx.db, COMPLETED).as_deref(), meta(&fx.db, NEXT).as_deref()), (Some(INSTANT), Some(later)));
    // For another database, decided where it would write.
    let refused = json!({ "outcome": "refused", "refusal": GENERATION_CHANGED, "failure": null });
    assert_eq!(record(&"0".repeat(32), ScanTiming { last_completed: some(later), next_scheduled: Some(None) }), refused);
    assert_eq!((meta(&fx.db, COMPLETED).as_deref(), meta(&fx.db, NEXT).as_deref()), (Some(INSTANT), Some(later)));
    assert_eq!(record(GENERATION, ScanTiming { last_completed: None, next_scheduled: Some(None) }), committed);
    assert_eq!((meta(&fx.db, COMPLETED).as_deref(), meta(&fx.db, NEXT)), (Some(INSTANT), None));
    assert_eq!(everything(), others);
    fx.idle();
}
