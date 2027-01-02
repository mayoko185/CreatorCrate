//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: the index of generated images is a class apart from every
//! request, which no authority and no absence of one reaches, and which its
//! caller's own database generation alone admits. So is the work on it: its
//! import, its repairs and the steps of a rebuild.

use super::catalogue::for_read;
use super::issuance::fixture;
use super::*;
use crate::persistence::publications::tests::{candidate, directory, publication};
use crate::publications::{CHANGE, GRANT, KIND, READ, REQUESTS};

const GRANTED: [&str; 4] = ["jobs", "recovery", "correlated", "authentication"];

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn acquire(submission: u64, generation: &str) -> Value {
    json!({
        "type": CHANGE, "submission": submission, "generation": generation, "operation": "acquire_intent", "intent": candidate(90, &directory("aaaaaaaa")),
    })
}

fn of_asset(generation: &str, operation: &str) -> Value {
    json!({ "type": READ, "generation": generation, "operation": operation, "project_id": 9, "asset_id": 90 })
}

/// Steps of the work on the index, each of its own kind.
fn steps(submission: u64, generation: &str) -> [Value; 5] {
    [
        json!({ "operation": "initialize_lifecycle" }),
        json!({ "operation": "import", "asset_id": 90, "outcome": "missing" }),
        json!({ "operation": "admit_repair" }),
        json!({ "operation": "recover_rebuild", "restart_automatic": true }),
        json!({ "operation": "claim_rebuild", "run_id": "r" }),
    ]
    .map(|mut step| {
        (step["type"], step["submission"], step["generation"]) = (CHANGE.into(), submission.into(), generation.into());
        step
    })
}

fn standing(generation: &str, operation: &str) -> Value {
    json!({ "type": READ, "generation": generation, "operation": operation })
}

fn ended(peer: &mut Peer, engine: &Engine, job: &Value) -> Value {
    let id = job["job_id"].as_u64().unwrap_or_else(|| panic!("{job}"));
    wait_for("the change ends", || {
        engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
    });
    assert_eq!(error(&peer.call(json!({ "type": "job_query", "job_id": id }))), "authority_required");
    let reply = peer.call(json!({ "type": "job_query", "job_id": id, "owner": job["owner"] }));
    peer.call(json!({ "type": "job_release", "job_id": id, "owner": job["owner"] }));
    reply["result"][KIND].clone()
}

fn told(peer: &mut Peer, accepted: &Value) -> Value {
    let named = |kind: &str| json!({ "type": kind, "read_id": accepted["read_id"], "owner": accepted["owner"] });
    let mut reply = Value::Null;
    for _ in 0..500 {
        reply = peer.call(named("read_query"));
        if reply["state"] != "pending" {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    peer.call(named("read_release"));
    reply
}

#[test]
fn no_authority_and_no_absence_of_one_reaches_the_index_of_generated_images() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let conn = fixture.application();
    let generation: String =
        conn.query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0)).unwrap();
    conn.execute_batch(
        "INSERT OR IGNORE INTO projects (id, title, slug, status, project_type) VALUES (9, 'q', 'q', 'tbd', 'images');
         INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present)
             VALUES (90, 9, 'a.png', 'a.png', 'png', 1, '2026-01-01', 1);",
    )
    .unwrap();
    let count = || conn.query_row("SELECT COUNT(*) FROM generated_image_publication_intents", [], |row| row.get::<_, i64>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &GRANTED, |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        for action in [READ, CHANGE, KIND] {
            let request = json!({ "type": "auth_begin", "operation": "authorize", "inputs": write(), "action": action, "target_submission": 1 });
            assert_eq!(peer.call(request)["type"], "error", "{action}");
        }
        // An authority resolved for anything is refused for being presented,
        // and so is either half of one, whatever it holds.
        let (_, held) = peer.authorize(for_read("catalogue_settings", "logs", None), write());
        let reads = [of_asset(&generation, "publication"), standing(&generation, "lifecycle"), standing(&generation, "rebuild")];
        for request in [acquire(1, &generation)].into_iter().chain(steps(1, &generation)).chain(reads) {
            assert_eq!(error(&peer.call(under(request.clone(), &held))), "malformed_message");
            for (member, value) in [("authority", json!(held.auth_id)), ("authority_owner", json!("1")), ("authority", json!(null)), ("authority_owner", json!(null))] {
                let mut half = request.clone();
                half[member] = value;
                assert_eq!(error(&peer.call(half)), "malformed_message", "{member}");
            }
        }
        peer.release(&held, "surrendered");
        // Nor is it a job a request submits.
        let mut target = for_submit(1);
        target["target_kind"] = KIND.into();
        target["target_project"] = GRANT.into();
        let (_, held) = peer.authorize(target, write());
        let job = json!({ "type": "job_submit", "submission": 1, "job": { "kind": KIND, "project": GRANT } });
        assert_eq!(error(&peer.call(under(job.clone(), &held))), "unsupported_job");
        assert_eq!(error(&peer.call(job)), "authority_required");
        peer.release(&held, "consumed");
        assert_eq!(count(), 0);

        // Another generation is refused where it arrives.
        for operation in ["publication", "intent", "protected"] {
            assert_eq!(error(&peer.call(of_asset(&"0".repeat(32), operation))), "generation_changed");
        }
        for request in [acquire(1, &"0".repeat(32))].into_iter().chain(steps(1, &"0".repeat(32))) {
            assert_eq!(error(&peer.call(request)), "generation_changed");
        }
        for operation in ["lifecycle", "rebuild"] {
            assert_eq!(error(&peer.call(standing(&"0".repeat(32), operation))), "generation_changed");
        }
        // What names no generation, or something of another table, is no request.
        // Nor is what a user asks for, which is an action, or a record itself.
        for (member, value) in [
            ("generation", json!(null)), ("operation", json!("app_meta")), ("operation", json!("queue_image_rebuild")), ("operation", json!("save_settings")),
            ("table", json!("assets")), ("sql", json!("DELETE")), ("key", json!("images.project_rebuild.v1")), ("record", json!("{}")),
        ] {
            let mut wrong = acquire(1, &generation);
            wrong[member] = value;
            assert_eq!(error(&peer.call(wrong)), "malformed_message", "{member}");
        }
        assert_eq!(count(), 0);

        let job = peer.call(acquire(1, &generation));
        assert_eq!((&job["type"], &job["kind"], &job["project"]), (&json!("job"), &json!(KIND), &json!(GRANT)), "{job}");
        // An operator's own authority to ask for exactly this job is told
        // nothing of it: it is its delivery owner's alone.
        let id = job["job_id"].as_u64().unwrap();
        let (_, held) = peer.authorize(for_job("job_query", id), write());
        assert_eq!(error(&peer.call(under(json!({ "type": "job_query", "job_id": id }), &held))), "owner_required");
        peer.release(&held, "consumed");
        let outcome = ended(peer, engine, &job);
        let intent = outcome["applied"]["intent"].clone();
        assert_eq!(intent["asset_id"], 90, "{outcome}");
        let accepted = peer.call(of_asset(&generation, "intent"));
        assert_eq!(told(peer, &accepted)["result"], json!({ "type": READ, "intent": intent }));
        let finalize = json!({
            "type": CHANGE, "submission": 2, "generation": generation, "operation": "finalize", "intent_id": intent["intent_id"],
            "publication": publication(90, &directory("aaaaaaaa")),
        });
        let job = peer.call(finalize);
        assert_eq!(ended(peer, engine, &job)["applied"], json!({ "finalized": true }));
        let accepted = peer.call(of_asset(&generation, "publication"));
        assert_eq!(told(peer, &accepted)["result"]["publication"], publication(90, &directory("aaaaaaaa")));
        assert_eq!(count(), 0);

        // The work on the index, as the application does it at a start.
        for (at, mut step) in steps(0, &generation).into_iter().enumerate() {
            step["submission"] = (3 + at).into();
            let job = peer.call(step.clone());
            assert_eq!(ended(peer, engine, &job)["outcome"], "committed", "{step}");
        }
        let accepted = peer.call(standing(&generation, "lifecycle"));
        let lifecycle: Value = serde_json::from_str(told(peer, &accepted)["result"]["lifecycle"].as_str().unwrap()).unwrap();
        assert_eq!(lifecycle["mode"], "upgrade");
        let accepted = peer.call(standing(&generation, "rebuild"));
        assert_eq!(told(peer, &accepted)["result"], json!({ "type": READ, "rebuild": null, "policy_current": false }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(REQUESTS.len(), 2);
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    drop(conn);
    fixture.finish();
}

/// A session that did not negotiate what the class needs is offered none of it.
#[test]
fn a_session_without_delivery_ownership_has_no_index_of_generated_images() {
    let fixture = fixture(&[]);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery"], |peer| {
        for request in [acquire(1, &"0".repeat(32)), of_asset(&"0".repeat(32), "intent")] {
            assert_eq!(error(&peer.call(request)), "unsupported_message");
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}
