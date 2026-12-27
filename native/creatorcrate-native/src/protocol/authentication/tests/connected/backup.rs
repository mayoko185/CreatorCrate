//! Through the actual transport, acceptance boundary, engine and read
//! service: a Backup listing and inspection are accepted under their
//! request's own reading authority, and an explicit verification only under
//! CSRF-verified authority, at its submission and at its gate.

use super::issuance::fixture;
use super::*;

const NAME: &str = "creatorcrate-2026-01-05T000000Z.sqlite";

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

/// The result of the Backup read `request`, accepted under reading authority
/// for `action`.
fn read(peer: &mut Peer, token: &str, request: &Value) -> Value {
    assert_eq!(error(&peer.call(request.clone())), "authority_required", "{request}");
    let (authorized, held) = peer.authorize(json!({ "action": request["type"] }), evidence(token, "", ""));
    assert_eq!(authorized["outcome"], "authorized", "{authorized}");
    let accepted = peer.call(under(request.clone(), &held));
    assert_eq!(accepted["state"], "pending", "{accepted}");
    peer.release(&held, "consumed");
    for _ in 0..500 {
        let reply = peer.call(json!({ "type": "read_query", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
        match reply["state"].as_str() {
            Some("completed") => {
                peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
                return reply["result"].clone();
            }
            Some("pending") => thread::sleep(Duration::from_millis(5)),
            _ => panic!("{reply}"),
        }
    }
    panic!("the read never completed");
}

#[test]
fn a_verification_needs_csrf_and_the_reads_only_the_requests_own_authority() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let managed = fixture.backups();
    managed.attach_observations(fixture.world.engine.resources()).unwrap();
    crate::backup::held::large_backup(managed.directory(), NAME);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let list = json!({ "type": "backup_list", "limit": 20 });
        let inspect = json!({ "type": "backup_inspect", "filename": NAME });
        let page = read(peer, &token, &list);
        assert_eq!((&page["total"], &page["entries"][0]["verification"]["status"]), (&json!(1), &json!("unverified")), "{page}");
        assert_eq!(read(peer, &token, &inspect)["verification"]["status"], "unverified");
        // The retired validation read is no request any more.
        assert_eq!(error(&peer.call(json!({ "type": "backup_validate", "filename": NAME }))), "unsupported_message");
        // One kind of reading authority is not another.
        let (_, held) = peer.authorize(json!({ "action": "backup_list" }), evidence(&token, "", ""));
        assert_eq!(error(&peer.call(under(inspect.clone(), &held))), "authority_mismatch");

        let submission = json!({ "action": "job_submit", "target_submission": 1, "target_kind": crate::backup::KIND, "target_project": crate::backup::GRANT });
        let submit = json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::backup::KIND, "project": crate::backup::GRANT } });
        // Without the session's CSRF token, or with another, no authority is
        // issued for the job; without authority it is not accepted.
        for forged in ["", "0123456789abcdef"] {
            let (refused, _) = peer.authorize(submission.clone(), evidence(&token, "", forged));
            assert_ne!(refused["outcome"], "authorized", "{refused}");
        }
        assert_eq!(error(&peer.call(submit.clone())), "authority_required");
        assert_eq!(managed.observed_verifications(), 0);
        let (authorized, held) = peer.authorize(submission, evidence(&token, "", &csrf));
        assert_eq!(authorized["outcome"], "authorized", "{authorized}");
        let accepted = peer.call(under(submit, &held));
        assert_eq!(accepted["type"], "job", "{accepted}");
        peer.release(&held, "consumed");
        let job = accepted["job_id"].as_u64().unwrap();

        // Its gate, which receives the operation, needs it again.
        let specification = json!({ "operation": "verify", "filename": NAME }).to_string();
        let gate = crate::archive::tests::waiting_token(&fixture.world.engine, job);
        let proceed = json!({
            "type": "job_proceed", "job_id": job, "owner": accepted["owner"], "token": gate, "offset": 0, "data": specification,
            "specification": { "bytes": specification.len(), "paths": 0 }, "proceed": true,
        });
        assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
        let (refused, _) = peer.authorize(for_job("job_proceed", job), evidence(&token, "", ""));
        assert_ne!(refused["outcome"], "authorized", "{refused}");
        assert_eq!(managed.observed_verifications(), 0, "nothing ran");
        let (_, held) = peer.authorize(for_job("job_proceed", job), evidence(&token, "", &csrf));
        let proceeded = peer.call(under(proceed, &held));
        assert_eq!(proceeded["type"], "job", "{proceeded}");
        peer.release(&held, "consumed");
        wait_for("the verification ends", || {
            fixture.world.engine.status(job).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = peer.call(json!({ "type": "job_query", "job_id": job, "owner": accepted["owner"] }));
        let outcome = &ended["result"][crate::backup::KIND];
        assert_eq!((&outcome["operation"], &outcome["outcome"]), (&json!("verify"), &json!("verified")), "{ended}");
        let page = read(peer, &token, &list);
        assert_eq!(page["entries"][0]["verification"], json!({ "status": "verified", "completed_at": outcome["completed_at"] }));
        assert_eq!(page["verification_counts"]["verified"], 1);
        assert_eq!(read(peer, &token, &inspect)["verification"]["errors"], json!([]));
    });
    assert_eq!(code, 0, "{diagnostics}");
    drop(jobs);
    wait_for("every reservation returned", || fixture.world.units() == baseline);
    fixture.finish();
}
