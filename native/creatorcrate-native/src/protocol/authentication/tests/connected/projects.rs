//! Through the actual transport, acceptance boundary, engine and write owner: a
//! project is created, renamed with its directory and deleted only under the
//! request's own authority and CSRF evidence, asked for twice: to submit the
//! work and to tell what it is.

use super::issuance::fixture;
use super::*;
use crate::projects::{GRANT, KIND};

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

#[test]
fn a_projects_lifecycle_is_an_operators_alone() {
    let fixture = fixture(&[]);
    let conn = fixture.application();
    let root = std::path::Path::new(conn.path().unwrap()).parent().unwrap().join("projects");
    let before: i64 = conn.query_row("SELECT count(*) FROM projects", [], |row| row.get(0)).unwrap();
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    let there = names();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let reader = || evidence(&token, "", "");
        let writer = || evidence(&token, "", &csrf);
        let target = |submission: u64| {
            let mut submitting = for_submit(submission);
            submitting["target_kind"] = KIND.into();
            submitting["target_project"] = GRANT.into();
            submitting
        };
        let submit = |submission: u64, grant: &str| json!({ "type": "job_submit", "submission": submission, "job": { "kind": KIND, "project": grant } });

        // Neither without evidence, nor under a project's own grant.
        for without in [reader(), evidence("", "", &csrf), evidence(&token, "", "another")] {
            let (denied, held) = peer.authorize(target(1), without);
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
        }
        assert_eq!(error(&peer.call(submit(1, GRANT))), "authority_required");
        let mut named = target(1);
        named["target_project"] = "7".into();
        let (_, held) = peer.authorize(named, writer());
        assert_eq!(error(&peer.call(under(submit(1, "7"), &held))), "malformed_message");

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
            let unchanged = names();
            let (denied, held) = peer.authorize(for_job("job_proceed", id), reader());
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
            assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
            assert_eq!(names(), unchanged, "nothing is done before it is authorized");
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
        let created = run(peer, json!({ "operation": "create", "fields": { "title": "Made here" } }));
        assert_eq!(created["outcome"], "done", "{created}");
        let id = created["id"].as_i64().unwrap();
        let directory = format!("{id:06}-made-here");
        assert_eq!(created["project"]["project_dir"], json!(directory));
        let marker = std::fs::read_to_string(root.join(&directory).join(".creatorcrate-owner")).unwrap();
        let secret = marker.trim_end().rsplit(' ').next().unwrap();
        assert!(!created.to_string().contains(secret), "no token is told");

        let moved = run(peer, json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": "Moved", "status": "tbd" } }));
        assert_eq!((&moved["outcome"], &moved["project"]["project_dir"]), (&json!("done"), &json!(format!("{id:06}-moved"))), "{moved}");
        assert_eq!(std::fs::read_to_string(root.join(format!("{id:06}-moved")).join(".creatorcrate-owner")).unwrap(), marker);

        let deleted = run(peer, json!({ "operation": "delete", "project": id }));
        assert_eq!((&deleted["outcome"], &deleted["cleanup"], &deleted["title"]), (&json!("done"), &json!("complete"), &json!("Moved")), "{deleted}");
        let again = run(peer, json!({ "operation": "delete", "project": id }));
        assert_eq!((&again["outcome"], &again["code"]), (&json!("refused"), &json!("project_not_found")));
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(fixture.world.units(), baseline);
    assert_eq!(names(), there);
    assert_eq!(conn.query_row("SELECT count(*) FROM projects", [], |row| row.get::<_, i64>(0)).unwrap(), before);
    drop(conn);
    fixture.finish();
}
