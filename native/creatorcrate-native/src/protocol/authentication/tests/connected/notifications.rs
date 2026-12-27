//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: the application's own notification work is a class apart. No
//! request's authority, whoever's it is, nor its absence, reaches it, and
//! nothing of it reaches what a request must be authorized for.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;
use crate::notifications::{GRANT, KIND, PROCEED, READ, SUBMIT};

const GRANTED: [&str; 4] = ["jobs", "recovery", "correlated", "authentication"];

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn page(kind: &str, job: &Value, token: &str, specification: &Value) -> Value {
    let text = specification.to_string();
    json!({
        "type": kind, "job_id": job["job_id"], "owner": job["owner"], "token": token, "offset": 0, "data": text,
        "specification": { "bytes": text.len(), "paths": 0 }, "proceed": true,
    })
}

fn ended(peer: &mut Peer, engine: &Engine, job: &Value) -> Value {
    let id = job["job_id"].as_u64().unwrap();
    wait_for("the operation ends", || {
        engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
    });
    let reply = peer.call(json!({ "type": "job_query", "job_id": id, "owner": job["owner"] }));
    peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }));
    reply
}

fn operate(peer: &mut Peer, engine: &Engine, submission: u64, specification: &Value) -> Value {
    let job = peer.call(json!({ "type": SUBMIT, "submission": submission }));
    assert_eq!((&job["type"], &job["kind"], &job["project"]), (&json!("job"), &json!(KIND), &json!(GRANT)), "{job}");
    let token = crate::archive::tests::waiting_token(engine, job["job_id"].as_u64().unwrap());
    assert_eq!(peer.call(page(PROCEED, &job, &token, specification))["type"], "job");
    ended(peer, engine, &job)["result"][KIND].clone()
}

#[test]
fn no_authority_and_no_absence_of_one_reaches_the_notification_class() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);

        // No authorization can be asked for it.
        for action in [READ, SUBMIT, PROCEED, KIND] {
            let request = json!({ "type": "auth_begin", "operation": "authorize", "inputs": write(), "action": action, "target_submission": 1 });
            assert_eq!(peer.call(request)["type"], "error", "{action}");
        }
        // One that is resolved for something else is no pass, and is refused
        // for being presented at all.
        let (_, held) = peer.authorize(for_read("catalogue_settings", "release_notifications", None), write());
        let configuration = json!({ "type": READ, "read": "configuration", "query": { "time_zone": "UTC" } });
        for request in [configuration.clone(), json!({ "type": SUBMIT, "submission": 1 }), json!({ "type": PROCEED, "job_id": 1, "token": "t", "offset": 0 })] {
            assert_eq!(error(&peer.call(under(request, &held))), "malformed_message");
        }
        peer.release(&held, "surrendered");

        // Nor can a request's own work be such an operation.
        let job = json!({ "kind": KIND, "project": GRANT });
        let mut target = for_submit(1);
        target["target_kind"] = KIND.into();
        target["target_project"] = GRANT.into();
        let (_, held) = peer.authorize(target, write());
        assert_eq!(error(&peer.call(under(json!({ "type": "job_submit", "submission": 1, "job": job }), &held))), "unsupported_job");
        peer.release(&held, "consumed");
        assert_eq!(error(&peer.call(json!({ "type": "job_submit", "submission": 1, "job": { "kind": KIND, "project": GRANT } }))), "authority_required");

        // What a request without an authority asks for stays refused.
        for request in [
            json!({ "type": "catalogue_settings", "read": "release_notifications", "query": { "time_zone": "UTC" } }),
            json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::changes::KIND, "project": crate::changes::GRANT } }),
            json!({ "type": "helper_read", "read": "status", "subject": "session:s", "query": {} }),
        ] {
            assert_eq!(error(&peer.call(request)), "authority_required");
        }

        // The class's own requests: read, then one operation.
        let read = peer.call(configuration);
        assert!(retained(peer, &read) > 0);
        let told = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"], "offset": 0 }));
        peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
        let generation = told["records"][0][1].as_str().unwrap().to_owned();
        assert_eq!(told["records"][0], json!([173, generation, 0, null, "UTC"]), "{told}");

        let job = peer.call(json!({ "type": SUBMIT, "submission": 1 }));
        let id = job["job_id"].as_u64().unwrap();
        let gate = crate::archive::tests::waiting_token(engine, id);
        let reconcile = json!({ "operation": "reconcile", "generation": generation, "destinations": {} });
        // An operator's verified authority for exactly this job neither
        // authorizes its specification nor sees or ends it.
        let (_, held) = peer.authorize(for_job("job_proceed", id), write());
        assert_eq!(error(&peer.call(under(page("job_proceed", &job, &gate, &reconcile), &held))), "gate_mismatch");
        peer.release(&held, "consumed");
        for kind in ["job_query", "job_cancel"] {
            let (_, held) = peer.authorize(for_job(kind, id), write());
            assert_eq!(error(&peer.call(under(json!({ "type": kind, "job_id": id }), &held))), "owner_required", "{kind}");
            peer.release(&held, "consumed");
        }
        let mut stranger = page(PROCEED, &job, &gate, &reconcile);
        stranger.as_object_mut().unwrap().remove("owner");
        assert_eq!(error(&peer.call(stranger)), "owner_required");
        assert_eq!(peer.call(page(PROCEED, &job, &gate, &reconcile))["type"], "job");
        let done = ended(peer, engine, &job);
        assert_eq!(done["result"][KIND]["applied"], json!({ "cancelled": { "email": 0, "ntfy": 0, "gotify": 0, "webhook": 0 }, "returned": 0 }), "{done}");

        // And this class authorizes nothing a request must be authorized for.
        let mut target = for_submit(2);
        target["target_kind"] = crate::changes::KIND.into();
        target["target_project"] = crate::changes::GRANT.into();
        let (_, held) = peer.authorize(target, write());
        let job = json!({ "kind": crate::changes::KIND, "project": crate::changes::GRANT });
        let change = peer.call(under(json!({ "type": "job_submit", "submission": 2, "job": job }), &held));
        peer.release(&held, "consumed");
        let gate = crate::archive::tests::waiting_token(engine, change["job_id"].as_u64().unwrap());
        let filter = json!({ "operation": "set_nsfw_filter", "enabled": true });
        assert_eq!(error(&peer.call(page(PROCEED, &change, &gate, &filter))), "gate_mismatch");
        peer.call(json!({ "type": "job_abandon", "job_id": change["job_id"], "owner": change["owner"] }));
        ended(peer, engine, &change);
        let stored = "SELECT COUNT(*) FROM app_meta WHERE key = 'nsfw_filter.enabled'";
        assert_eq!(fixture.application().query_row(stored, [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}

/// A claim made in one database generation settles nothing in another, even
/// where the delivery and the claim's token are the very same.
#[test]
fn a_claim_of_another_generation_settles_nothing_although_it_matches() {
    let fixture = fixture(&[]);
    let at = "2026-01-01T00:00:00.000Z";
    fixture
        .application()
        .execute_batch(&format!(
            "INSERT INTO releases (id, project_id, title, planned_date) VALUES (5, 7, 'r', '2026-01-01');
             INSERT INTO release_notification_occurrences (event_id, release_id, occurrence_key, reason, schedule_fingerprint, due_at, payload_json, created_at)
                 VALUES ('e', 5, 'k', 'release.scheduled', '{}', '{at}', '{{}}', '{at}');
             INSERT INTO release_notification_deliveries (delivery_id, event_id, channel, destination_identity, activation_generation, state,
                     attempt_count, claim_token, claim_expires_at, created_at, updated_at)
                 VALUES ('d', 'e', 'ntfy', '{}', 1, 'sending', 1, 'c', '2999-01-01T00:00:00.000Z', '{at}', '{at}');",
            "f".repeat(64),
            "a".repeat(64)
        ))
        .unwrap();
    let generation: String = fixture
        .application()
        .query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0))
        .unwrap();
    let state = || fixture.application().query_row("SELECT state || attempt_count FROM release_notification_deliveries", [], |row| row.get::<_, String>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let earlier = "0".repeat(32);
        let claimed = |operation: &str, generation: &str| json!({ "operation": operation, "generation": generation, "delivery": "d", "claim": "c" });
        let mut completing = claimed("complete", &earlier);
        completing["outcome"] = "accepted".into();
        let mut checking = claimed("check", &earlier);
        checking["time_zone"] = "UTC".into();
        checking["destinations"] = json!({ "ntfy": "a".repeat(64) });
        let result = json!({ "operation": "record_result", "generation": earlier, "channel": "ntfy", "outcome": "accepted" });
        for (index, specification) in [completing.clone(), checking, claimed("relinquish", &earlier), result].iter().enumerate() {
            let told = operate(peer, engine, index as u64 + 1, specification);
            assert_eq!((&told["outcome"], &told["refusal"]), (&json!("refused"), &json!("stale_generation")), "{told}");
            assert_eq!(state(), "sending1");
        }
        let results = "SELECT COUNT(*) FROM app_meta WHERE key LIKE 'release_notifications%'";
        assert_eq!(fixture.application().query_row(results, [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        completing["generation"] = generation.clone().into();
        let told = operate(peer, engine, 5, &completing);
        assert_eq!(told["applied"], json!({ "applied": true, "state": "accepted", "next_attempt_at": null }), "{told}");
        assert_eq!(state(), "accepted1");
        // An operation Core does not know, or that is malformed, does nothing.
        let told = operate(peer, engine, 6, &json!({ "operation": "sql", "generation": generation }));
        assert_eq!(told, Value::Null);
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}
