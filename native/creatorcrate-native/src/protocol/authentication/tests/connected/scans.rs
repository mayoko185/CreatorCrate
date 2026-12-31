//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: the application's own project scans are a class apart. No
//! request's authority, whoever's it is, nor its absence, reaches it; nothing
//! of it reaches another class of work, or what a request must be authorized
//! for.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;
use crate::persistence::tests::GENERATION;
use crate::scan::scheduled::{KIND, PROCEED, READ, REQUESTS, SCHEDULE_KIND, SUBMIT};

const GRANTED: [&str; 4] = ["jobs", "recovery", "correlated", "authentication"];
const INSTANT: &str = "2026-01-01T00:15:00.000Z";

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn eligible(generation: &str) -> Value {
    json!({ "type": READ, "operation": "eligible_projects", "generation": generation })
}

fn project(submission: u64, project: &str) -> Value {
    json!({ "type": SUBMIT, "submission": submission, "operation": "project", "generation": GENERATION, "project": project })
}

fn schedule(submission: u64) -> Value {
    json!({ "type": SUBMIT, "submission": submission, "operation": "schedule", "generation": GENERATION, "next_scheduled_at": INSTANT })
}

fn proceed(operation: &str, job: &Value, token: &str) -> Value {
    json!({
        "type": PROCEED, "job_id": job["job_id"], "owner": job["owner"], "token": token, "offset": 0, "proceed": true,
        "operation": operation, "generation": GENERATION,
    })
}

fn gate(engine: &Engine, job: &Value) -> String {
    crate::archive::tests::waiting_token(engine, job["job_id"].as_u64().unwrap_or_else(|| panic!("{job}")))
}

fn ended(peer: &mut Peer, engine: &Engine, job: &Value) -> Value {
    let id = job["job_id"].as_u64().unwrap();
    wait_for("the operation ends", || {
        engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
    });
    let reply = peer.call(json!({ "type": "job_query", "job_id": id, "owner": job["owner"] }));
    assert_eq!(peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }))["type"], "job");
    assert_eq!(error(&peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }))), "owner_unknown", "its owner ends with its record");
    reply
}

#[test]
fn no_authority_and_no_absence_of_one_reaches_the_applications_own_scans() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let timing = || {
        fixture
            .application()
            .query_row("SELECT group_concat(key || '=' || value) FROM app_meta WHERE key LIKE 'auto_scan.%'", [], |row| row.get::<_, Option<String>>(0))
            .unwrap()
    };
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        // No authorization can be asked for it.
        for action in REQUESTS.into_iter().chain([KIND, SCHEDULE_KIND]) {
            let request = json!({ "type": "auth_begin", "operation": "authorize", "inputs": write(), "action": action, "target_submission": 1 });
            assert_eq!(peer.call(request)["type"], "error", "{action}");
        }
        // One resolved for anything else is refused for being presented.
        let (_, held) = peer.authorize(for_read("catalogue_settings", "application", None), write());
        let anything = json!({ "job_id": 1, "owner": "1" });
        for request in [eligible(GENERATION), project(1, "7"), schedule(1), proceed("project", &anything, "t")] {
            assert_eq!(error(&peer.call(under(request.clone(), &held))), "malformed_message", "{request}");
            for (member, value) in [("authority", json!(held.auth_id)), ("authority_owner", json!("1")), ("authority", Value::Null)] {
                let mut one = request.clone();
                one[member] = value;
                assert_eq!(error(&peer.call(one)), "malformed_message", "{member} {request}");
            }
        }
        peer.release(&held, "surrendered");
        // Nor is it a job a request submits.
        for kind in [KIND, SCHEDULE_KIND, SUBMIT] {
            let mut target = for_submit(1);
            target["target_kind"] = kind.into();
            target["target_project"] = "7".into();
            let (_, held) = peer.authorize(target, write());
            let job = json!({ "type": "job_submit", "submission": 1, "job": { "kind": kind, "project": "7" } });
            assert_eq!(error(&peer.call(under(job.clone(), &held))), "unsupported_job");
            assert_eq!(error(&peer.call(job)), "authority_required");
            peer.release(&held, "consumed");
        }
        // What a request without an authority asks for stays refused: a
        // person's scan and what the Settings pages show among it.
        for request in [
            json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::scan::KIND, "project": "7", "log": "activity" } }),
            json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::scan::KIND, "project": "7", "log": "diagnostic" } }),
            json!({ "type": "catalogue_settings", "read": "application", "query": {} }),
        ] {
            assert_eq!(error(&peer.call(request.clone())), "authority_required", "{request}");
        }
        // Another database is refused before anything is accepted.
        let other = "0".repeat(32);
        for mut request in [eligible(&other), project(1, "7"), schedule(1), proceed("project", &anything, "t")] {
            request["generation"] = other.clone().into();
            assert_eq!(error(&peer.call(request.clone())), "generation_changed", "{request}");
        }
        assert_eq!(timing(), None);

        // The class's own work, told to its delivery owner alone.
        let scan = peer.call(project(1, "7"));
        assert_eq!((&scan["type"], &scan["kind"], &scan["project"], &scan["state"]), (&json!("job"), &json!(KIND), &json!("project-scan:7"), &json!("queued")), "{scan}");
        let id = scan["job_id"].as_u64().unwrap();
        let (_, held) = peer.authorize(for_job("job_query", id), write());
        assert_eq!(error(&peer.call(under(json!({ "type": "job_query", "job_id": id }), &held))), "owner_required");
        peer.release(&held, "consumed");
        let (_, held) = peer.authorize(for_job("job_cancel", id), write());
        assert_eq!(error(&peer.call(under(json!({ "type": "job_cancel", "job_id": id }), &held))), "owner_required");
        peer.release(&held, "consumed");
        for request in [json!({ "type": "job_abandon", "job_id": id }), json!({ "type": "job_release", "job_id": id }), json!({ "type": "job_query", "job_id": id })] {
            assert!(["owner_required", "authority_required"].contains(&error(&peer.call(request.clone()))), "{request}");
        }
        // Its project has one now, so no other is made, nor a job for it.
        assert_eq!(
            peer.call(project(2, "7")).as_object().unwrap().iter().filter(|(name, _)| *name != "id").map(|(_, value)| value.clone()).collect::<Vec<_>>(),
            [json!("skipped_active"), json!("7"), json!("scan_skipped")]
        );

        // Each gate is opened by its own class and operation alone.
        let open = gate(engine, &scan);
        let page = |kind: &str| json!({ "type": kind, "job_id": id, "owner": scan["owner"], "token": open, "offset": 0, "proceed": true });
        let (_, held) = peer.authorize(for_job("job_proceed", id), write());
        assert_eq!(error(&peer.call(under(page("job_proceed"), &held))), "gate_mismatch");
        peer.release(&held, "consumed");
        assert_eq!(error(&peer.call(page(crate::notifications::PROCEED))), "gate_mismatch");
        assert_eq!(error(&peer.call(proceed("schedule", &scan, &open))), "gate_mismatch");
        for (member, value) in [("data", json!("{}")), ("specification", json!({ "bytes": 2 }))] {
            let mut carrying = proceed("project", &scan, &open);
            carrying[member] = value;
            assert_eq!(error(&peer.call(carrying)), "malformed_message", "{member}");
        }
        assert_eq!(peer.call(proceed("project", &scan, &open))["gate"]["state"], "authorized");
        let told = ended(peer, engine, &scan);
        assert_eq!((&told["state"], &told["result"][crate::scan::KIND]["code"]), (&json!("failed"), &json!("UNBOUND")), "{told}");

        // Another class's gate is not opened by this one's.
        let notice = peer.call(json!({ "type": crate::notifications::SUBMIT, "submission": 3 }));
        let opened = gate(engine, &notice);
        for operation in ["project", "schedule"] {
            assert_eq!(error(&peer.call(proceed(operation, &notice, &opened))), "gate_mismatch");
        }
        peer.call(json!({ "type": "job_abandon", "job_id": notice["job_id"], "owner": notice["owner"] }));
        ended(peer, engine, &notice);
        let mut target = for_submit(4);
        target["target_kind"] = crate::scan::KIND.into();
        target["target_project"] = "7".into();
        let (_, held) = peer.authorize(target, write());
        let manual = peer.call(under(json!({ "type": "job_submit", "submission": 4, "job": { "kind": crate::scan::KIND, "project": "7", "log": "activity" } }), &held));
        peer.release(&held, "consumed");
        let opened = gate(engine, &manual);
        assert_eq!(error(&peer.call(proceed("project", &manual, &opened))), "gate_mismatch");
        peer.call(json!({ "type": "job_abandon", "job_id": manual["job_id"], "owner": manual["owner"] }));
        ended(peer, engine, &manual);

        let recording = peer.call(schedule(5));
        assert_eq!(recording["kind"], SCHEDULE_KIND, "{recording}");
        let opened = gate(engine, &recording);
        assert_eq!(peer.call(proceed("schedule", &recording, &opened))["type"], "job");
        assert_eq!(ended(peer, engine, &recording)["result"], json!({ SCHEDULE_KIND: { "outcome": "committed", "refusal": null, "failure": null } }));
        assert_eq!(timing(), Some(format!("auto_scan.next_scheduled_at={INSTANT}")));
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}

/// The projects as one snapshot in as many pages as they take: the active
/// ones alone, by title without regard to case, then by id.
#[test]
fn the_scanned_projects_come_in_their_order_page_by_page() {
    const PROJECTS: i64 = 9_000;
    let fixture = fixture(&[]);
    {
        let conn = fixture.application();
        conn.execute_batch("BEGIN; DELETE FROM projects WHERE id = 7").unwrap();
        for at in 0..PROJECTS {
            // Titles repeat in another case, and descend against the ids.
            let title = format!("{} {:05}", if at % 2 == 0 { "Title" } else { "tITLE" }, (PROJECTS - at) / 4);
            let (status, archived) = match at % 10 {
                3 => ("archived", None),
                7 => ("tbd", Some("2026-01-01T00:00:00.000Z")),
                _ => ("tbd", None),
            };
            conn.execute(
                "INSERT INTO projects (id, title, slug, status, project_type, archived_at) VALUES (?1, ?2, 'p' || ?1, ?3, 'images', ?4)",
                rusqlite::params![100_000_000_000 + at, title, status, archived],
            )
            .unwrap();
        }
        conn.execute_batch(
            r#"COMMIT; INSERT INTO app_meta VALUES ('project_ownership.adoption.v1', '{"version":1,"phase":"completed","cursor":0,"upperBound":0,
                "counts":{"bound":0,"adopted":0,"completed":0,"notRequired":0,"retryable":0,"recoveryRequired":0}}')"#,
        )
        .unwrap();
    }
    let expected: Vec<i64> = {
        let conn = fixture.application();
        let mut statement = conn
            .prepare("SELECT id FROM projects WHERE archived_at IS NULL AND status <> 'archived' ORDER BY title COLLATE NOCASE ASC, id ASC")
            .unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(expected.len(), 7_200);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let read = peer.call(eligible(GENERATION));
        let bytes = retained(peer, &read);
        let (mut offset, mut pages, mut told) = (0, 0, Vec::new());
        while offset < bytes {
            let page = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"], "offset": offset }));
            for record in page["records"].as_array().unwrap_or_else(|| panic!("{page}")) {
                assert_eq!((record.as_array().unwrap().len(), &record[0]), (2, &json!(crate::persistence::browsing::tag::SCANNED)));
                told.push(record[1].as_i64().unwrap());
            }
            offset = page["next"].as_u64().unwrap();
            pages += 1;
        }
        assert!(pages > 1, "{pages} pages");
        assert!(told == expected, "the projects are not told in their order");
        peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}
