//! Through the actual transport, acceptance boundary, engine and write owner:
//! the files of assets are renamed, moved, copied and deleted only under the
//! request's own authority and CSRF evidence, asked for twice: to submit the
//! work and to tell what it is.

use super::issuance::fixture;
use super::*;
use crate::assets::{GRANT, KIND};

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

#[test]
fn a_change_of_an_assets_file_is_an_operators_alone() {
    let fixture = fixture(&[]);
    let conn = fixture.application();
    let token = "d".repeat(64);
    conn.execute_batch(&format!(
        "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (77, 'x', 'x', 'tbd', 'images', '000077-x');
         INSERT INTO project_directory_ownership (project_id, token, state) VALUES (77, '{token}', 'bound');
         INSERT INTO assets (id, project_id, relative_path, filename) VALUES (770, 77, 'a.png', 'a.png');"
    ))
    .unwrap();
    let root = std::path::Path::new(conn.path().unwrap()).parent().unwrap().join("projects/000077-x");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {token}\n")).unwrap();
    std::fs::write(root.join("a.png"), "x").unwrap();
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (session, csrf) = peer.operator();
        let reader = || evidence(&session, "", "");
        let writer = || evidence(&session, "", &csrf);
        let target = |submission: u64| {
            let mut submitting = for_submit(submission);
            submitting["target_kind"] = KIND.into();
            submitting["target_project"] = GRANT.into();
            submitting
        };
        let submit = |submission: u64, grant: &str| json!({ "type": "job_submit", "submission": submission, "job": { "kind": KIND, "project": grant } });

        // Neither without evidence, nor under a project's own grant.
        for without in [reader(), evidence("", "", &csrf), evidence(&session, "", "another")] {
            let (denied, held) = peer.authorize(target(1), without);
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
        }
        assert_eq!(error(&peer.call(submit(1, GRANT))), "authority_required");
        let mut named = target(1);
        named["target_project"] = "77".into();
        let (_, held) = peer.authorize(named, writer());
        assert_eq!(error(&peer.call(under(submit(1, "77"), &held))), "malformed_message");

        let mut submission = 1;
        let mut run = |peer: &mut Peer, specification: Value| {
            submission += 1;
            let (_, held) = peer.authorize(target(submission), writer());
            let accepted = peer.call(under(submit(submission, GRANT), &held));
            peer.release(&held, "consumed");
            let (id, owner) = (accepted["job_id"].as_u64().unwrap_or_else(|| panic!("{accepted}")), accepted["owner"].as_str().unwrap().to_owned());
            let text = specification.to_string();
            let proceed = json!({
                "type": "job_proceed", "job_id": id, "owner": owner, "token": crate::archive::tests::waiting_token(engine, id), "offset": 0,
                "data": text, "specification": { "bytes": text.len(), "paths": 0 }, "proceed": true,
            });
            let (denied, held) = peer.authorize(for_job("job_proceed", id), reader());
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
            assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
            let (_, held) = peer.authorize(for_job("job_proceed", id), writer());
            assert_eq!(peer.call(under(proceed, &held))["type"], "job");
            peer.release(&held, "consumed");
            wait_for("the job ends", || {
                engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
            });
            let ended = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
            peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
            ended["result"][KIND].clone()
        };
        let renamed = run(peer, json!({ "operation": "rename", "project": 77, "asset": 770, "name": "b.png" }));
        assert_eq!((&renamed["outcome"], &renamed["asset"]["relative_path"]), (&json!("done"), &json!("b.png")), "{renamed}");
        assert!(!renamed.to_string().contains(&token), "no token is told");
        let refused = run(peer, json!({ "operation": "move", "project": 77, "asset": 770, "category": null }));
        assert_eq!((&refused["outcome"], &refused["code"]), (&json!("refused"), &json!("UNCHANGED_LOCATION")));
        // What is done with several is the same kind of work.
        let planned = run(peer, json!({ "operation": "plan_rename", "project": 77, "assets": [770], "names": ["c"] }));
        assert_eq!((&planned["outcome"], &planned["codes"], &planned["legend"]), (&json!("done"), &json!("AA=="), &json!([])), "{planned}");
        let renamed = run(peer, json!({ "operation": "rename_batch", "project": 77, "assets": [770], "names": ["c"] }));
        assert_eq!((&renamed["outcome"], &renamed["count"]), (&json!("done"), &json!(1)), "{renamed}");
        let refused = run(peer, json!({ "operation": "copy_batch", "project": 77, "assets": [770], "category": null }));
        assert_eq!((&refused["outcome"], &refused["code"]), (&json!("refused"), &json!("COPY_DESTINATION_CONFLICT")));
        assert_eq!(run(peer, json!({ "operation": "delete_batch", "project": 77, "assets": [770] }))["outcome"], "done");
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(fixture.world.units(), baseline);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "nothing is left but the marker");
    drop(conn);
    fixture.finish();
}
