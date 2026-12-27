//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: what the application observes about itself is a class apart
//! from every request and from its notification work; what an operator reads,
//! exports and clears of the log needs that request's own authority; and
//! whether the database answers is anyone's to ask and tells nothing else.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;
use crate::observations::{APPEND, GRANT, KIND, PRUNE, REQUESTS};

const GRANTED: [&str; 4] = ["jobs", "recovery", "correlated", "authentication"];

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn append(submission: u64, generation: &str, event: &str) -> Value {
    json!({
        "type": APPEND, "submission": submission, "generation": generation, "occurred_at_ms": 1_000, "level": "warn", "kind": "diagnostic",
        "subsystem": "http", "event": event, "message": "token = t", "project_id": 4_000, "correlation_id": null, "context": { "n": 1 },
    })
}

fn ended(peer: &mut Peer, engine: &Engine, job: &Value) -> Value {
    let id = job["job_id"].as_u64().unwrap_or_else(|| panic!("{job}"));
    wait_for("the operation ends", || {
        engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
    });
    assert_eq!(error(&peer.call(json!({ "type": "job_query", "job_id": id }))), "authority_required");
    let reply = peer.call(json!({ "type": "job_query", "job_id": id, "owner": job["owner"] }));
    peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }));
    reply["result"].clone()
}

#[test]
fn no_authority_and_no_absence_of_one_reaches_the_observation_class() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let generation: String = fixture
        .application()
        .query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0))
        .unwrap();
    let count = || fixture.application().query_row("SELECT COUNT(*) FROM application_logs", [], |row| row.get::<_, i64>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        for action in [APPEND, PRUNE, KIND, crate::health::READ] {
            let request = json!({ "type": "auth_begin", "operation": "authorize", "inputs": write(), "action": action, "target_submission": 1 });
            assert_eq!(peer.call(request)["type"], "error", "{action}");
        }
        // An authority resolved for anything is refused for being presented.
        let (_, held) = peer.authorize(for_read("catalogue_settings", "logs", None), write());
        for request in [append(1, &generation, "x"), json!({ "type": PRUNE, "submission": 1, "generation": generation }), json!({ "type": crate::health::READ })] {
            assert_eq!(error(&peer.call(under(request.clone(), &held))), "malformed_message");
            let mut owner = request;
            owner["authority_owner"] = "1".into();
            assert_eq!(error(&peer.call(owner)), "malformed_message");
        }
        peer.release(&held, "surrendered");
        // Nor is it a job a request submits, or a notification operation.
        for (kind, project) in [(KIND, GRANT), (APPEND, GRANT), (PRUNE, GRANT)] {
            let mut target = for_submit(1);
            target["target_kind"] = kind.into();
            target["target_project"] = project.into();
            let (_, held) = peer.authorize(target, write());
            let job = json!({ "type": "job_submit", "submission": 1, "job": { "kind": kind, "project": project } });
            assert_eq!(error(&peer.call(under(job.clone(), &held))), "unsupported_job");
            assert_eq!(error(&peer.call(job)), "authority_required");
            peer.release(&held, "consumed");
        }
        // What a request without an authority asks for stays refused, and so
        // is everything of the log an operator may ask for.
        for request in [
            json!({ "type": "catalogue_settings", "read": "logs", "query": {} }),
            json!({ "type": "catalogue_settings", "read": "log_choices", "query": {} }),
            json!({ "type": "catalogue_settings", "read": "log_export", "query": {} }),
            json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::changes::KIND, "project": crate::changes::GRANT } }),
            json!({ "type": "helper_read", "read": "logs", "subject": "session:s", "query": {} }),
        ] {
            assert_eq!(error(&peer.call(request.clone())), "authority_required", "{request}");
        }
        assert_eq!(count(), 0);

        // The class's own two requests.
        let job = peer.call(append(1, &generation, "logging.cleared"));
        assert_eq!((&job["type"], &job["kind"], &job["project"]), (&json!("job"), &json!(KIND), &json!(GRANT)), "{job}");
        // An operator's own authority to ask for exactly this job is told
        // nothing of it: it is its delivery owner's alone.
        let id = job["job_id"].as_u64().unwrap();
        let (_, held) = peer.authorize(for_job("job_query", id), write());
        assert_eq!(error(&peer.call(under(json!({ "type": "job_query", "job_id": id }), &held))), "owner_required");
        peer.release(&held, "consumed");
        let told = ended(peer, engine, &job);
        assert_eq!(told, json!({ KIND: { "operation": "append", "outcome": "committed", "refusal": null, "removed": null, "failure": null } }));
        let stale = peer.call(append(2, &"0".repeat(32), "stale"));
        assert_eq!(ended(peer, engine, &stale)[KIND]["refusal"], "stale_generation");
        assert_eq!(count(), 1, "whatever it is called, it is one record");
        let stored = fixture.application().query_row("SELECT message || project_id FROM application_logs", [], |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(stored, "[redacted secret]4000");
        let prune = peer.call(json!({ "type": PRUNE, "submission": 3, "generation": generation }));
        assert_eq!(ended(peer, engine, &prune)[KIND]["removed"], 1, "a record of 1970 is kept too long");
        // What is no record is refused before it is a job.
        for (member, value, code) in [
            ("level", json!("debug"), "debug_disabled"),
            ("level", json!("loud"), "malformed_message"),
            ("sql", json!("DELETE"), "malformed_message"),
            ("context", json!([]), "malformed_message"),
        ] {
            let mut wrong = append(4, &generation, "e");
            wrong[member] = value;
            assert_eq!(error(&peer.call(wrong)), code, "{member}");
        }
        assert_eq!(count(), 0);
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(REQUESTS.len(), 2);
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}

#[test]
fn an_operator_reads_with_its_session_and_clears_with_its_csrf_evidence_too() {
    let fixture = fixture(&[]);
    fixture
        .application()
        .execute_batch("INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json) VALUES (1, 'info', 'activity', 's', 'before', 'm', '{}'), (2, 'info', 'activity', 's', 'before', 'm', '{}')")
        .unwrap();
    let events = || fixture.application().query_row("SELECT group_concat(event || context_json) FROM application_logs", [], |row| row.get::<_, String>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let (token, csrf) = peer.operator();
        for read in ["logs", "log_choices", "log_export"] {
            let (_, held) = peer.authorize(for_read("catalogue_settings", read, None), evidence(&token, "", ""));
            let reply = peer.call(under(json!({ "type": "catalogue_settings", "read": read, "query": {} }), &held));
            assert!(retained(peer, &reply) > 0, "{read}");
            peer.call(json!({ "type": "read_release", "read_id": reply["read_id"], "owner": reply["owner"] }));
            peer.release(&held, "consumed");
        }
        // The read of one is no authority for another.
        let (_, held) = peer.authorize(for_read("catalogue_settings", "logs", None), evidence(&token, "", ""));
        assert_eq!(error(&peer.call(under(json!({ "type": "catalogue_settings", "read": "log_export", "query": {} }), &held))), "authority_mismatch");
        peer.release(&held, "consumed");

        // A clearing is a change: refused at its submission and again at the
        // page that authorizes it without the session's CSRF evidence.
        let mut target = for_submit(1);
        target["target_kind"] = crate::changes::KIND.into();
        target["target_project"] = crate::changes::GRANT.into();
        let submit = json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::changes::KIND, "project": crate::changes::GRANT } });
        let (denied, held) = peer.authorize(target.clone(), evidence(&token, "", &"0".repeat(csrf.len())));
        assert_eq!(denied, json!({ "outcome": "denied", "code": "csrf_invalid" }));
        peer.release(&held, "consumed");
        let (_, held) = peer.authorize(target, evidence(&token, "", &csrf));
        let job = peer.call(under(submit, &held));
        peer.release(&held, "consumed");
        let id = job["job_id"].as_u64().unwrap_or_else(|| panic!("{job}"));
        let gate = crate::archive::tests::waiting_token(engine, id);
        let text = json!({ "operation": "clear_logs" }).to_string();
        let page = json!({
            "type": "job_proceed", "job_id": id, "owner": job["owner"], "token": gate, "offset": 0, "data": text,
            "specification": { "bytes": text.len(), "paths": 0 }, "proceed": true,
        });
        assert_eq!(error(&peer.call(page.clone())), "authority_required");
        assert_eq!(events(), "before{},before{}");
        let (_, held) = peer.authorize(for_job("job_proceed", id), evidence(&token, "", &csrf));
        assert_eq!(peer.call(under(page, &held))["type"], "job");
        peer.release(&held, "consumed");
        wait_for("the clearing ends", || engine.status(id).is_ok_and(|job| job.state == crate::jobs::JobState::Succeeded));
        let reply = peer.call(json!({ "type": "job_query", "job_id": id, "owner": job["owner"] }));
        assert_eq!(reply["result"][crate::changes::KIND]["applied"], json!({ "count": 2 }), "{reply}");
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }));
        assert_eq!(events(), "logging.cleared{\"deletedCount\":2}");
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}

#[test]
fn whether_the_database_answers_takes_nothing_and_tells_nothing_else() {
    let fixture = fixture(&[]);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        for member in ["read", "query", "subject", "sql", "table", "target", "owner"] {
            assert_eq!(error(&peer.call(json!({ "type": crate::health::READ, member: "x" }))), "malformed_message", "{member}");
        }
        // No operator, no visitor and no capability is behind it.
        let accepted = peer.call(json!({ "type": crate::health::READ }));
        let mut reply = Value::Null;
        for _ in 0..500 {
            reply = peer.call(json!({ "type": "read_query", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
            if reply["state"] != "pending" {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((&reply["state"], &reply["result"]), (&json!("completed"), &json!({ "type": "health" })), "{reply}");
        peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}
