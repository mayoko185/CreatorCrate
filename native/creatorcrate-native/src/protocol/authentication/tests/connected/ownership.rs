//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: looking at the ownership of a project's directory is a read
//! under the request's own authority, and recovering it is new work that needs
//! its CSRF evidence, twice.

use super::catalogue::for_read;
use super::issuance::fixture;
use super::*;
use crate::ownership::recovery::{KIND, READ};
use crate::persistence::tests::GENERATION;

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn look(project: &str) -> Value {
    json!({ "type": "catalogue_projects", "read": READ, "subject": project, "query": {} })
}

#[test]
fn a_recovery_is_shown_to_a_reader_and_carried_out_for_an_operator_alone() {
    let fixture = fixture(&[]);
    let conn = fixture.application();
    conn.execute_batch(
        r#"UPDATE projects SET project_dir = '000007-p' WHERE id = 7;
           INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.7', '{"version":1,"status":"recovery-required","reason":"manifest-missing"}')"#,
    )
    .unwrap();
    let directory = std::path::Path::new(conn.path().unwrap()).parent().unwrap().join("projects/000007-p");
    std::fs::create_dir(&directory).unwrap();
    let marker = directory.join(".creatorcrate-owner");
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let reader = || evidence(&token, "", "");
        let writer = || evidence(&token, "", &csrf);

        assert_eq!(error(&peer.call(look("project:7"))), "authority_required");
        for target in [
            for_read("catalogue_projects", READ, Some("project:8")),
            for_read("catalogue_projects", "workspace", Some("project:7")),
            for_read("catalogue_assets", READ, Some("project:7")),
        ] {
            let (_, held) = peer.authorize(target.clone(), reader());
            assert_eq!(error(&peer.call(under(look("project:7"), &held))), "authority_mismatch", "{target}");
        }
        let (_, held) = peer.authorize(for_read("catalogue_projects", READ, Some("7")), reader());
        assert_eq!(error(&peer.call(under(look("7"), &held))), "malformed_message");

        // Shown without CSRF evidence, as the page that asks for it is.
        let (_, held) = peer.authorize(for_read("catalogue_projects", READ, Some("project:7")), reader());
        let read = peer.call(under(look("project:7"), &held));
        let query = json!({ "type": "read_query", "read_id": read["read_id"], "owner": read["owner"] });
        let shown = loop {
            let reply = peer.call(query.clone());
            match reply["state"].as_str() {
                Some("pending") => thread::sleep(Duration::from_millis(2)),
                Some("completed") => break reply["result"]["recovery"].clone(),
                _ => panic!("{reply}"),
            }
        };
        peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
        assert_eq!((&shown["action"], &shown["plan"], &shown["marker"]), (&json!("recover"), &json!("create-marker"), &json!("missing")), "{shown}");
        assert!(!marker.exists());

        let mut submitting = for_submit(1);
        submitting["target_kind"] = KIND.into();
        submitting["target_project"] = "7".into();
        let job = json!({ "type": "job_submit", "submission": 1, "job": { "kind": KIND, "project": "7", "status_version": shown["status_version"] } });
        for without in [reader(), evidence("", "", &csrf)] {
            let (denied, held) = peer.authorize(submitting.clone(), without);
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
        }
        assert_eq!(error(&peer.call(job.clone())), "authority_required");
        let (_, held) = peer.authorize(submitting, writer());
        let accepted = peer.call(under(job, &held));
        peer.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap_or_else(|| panic!("{accepted}")), accepted["owner"].as_str().unwrap().to_owned());

        // Its gate carries no specification and needs the evidence again.
        let mut proceed = json!({
            "type": "job_proceed", "job_id": id, "owner": owner, "token": crate::archive::tests::waiting_token(engine, id), "offset": 0, "proceed": true,
        });
        assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
        let (denied, held) = peer.authorize(for_job("job_proceed", id), reader());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        assert!(!marker.exists());
        let (_, held) = peer.authorize(for_job("job_proceed", id), writer());
        proceed = under(proceed, &held);
        assert_eq!(peer.call(proceed)["type"], "job");
        peer.release(&held, "consumed");
        wait_for("the recovery ends", || engine.status(id).is_ok_and(|job| job.state == crate::jobs::JobState::Succeeded));
        let told = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        assert_eq!(told["result"][KIND]["outcome"], "recovered", "{told}");
        assert_eq!(told["result"][KIND]["recovery"]["action"], "none");
        let bound: String = conn.query_row("SELECT token FROM project_directory_ownership WHERE project_id = 7 AND state = 'bound'", [], |row| row.get(0)).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), format!("creatorcrate-owner/1 {bound}\n"));
        assert!(!told.to_string().contains(&bound), "no token is told");
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(fixture.world.units(), baseline);
    drop(conn);
    fixture.finish();
}

/// The application's own scans are told of no project before adoption looked at
/// every one, and which there are from then on.
#[test]
fn no_project_is_scanned_by_itself_before_adoption_is_done() {
    let fixture = fixture(&[]);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let mut told = || {
            let read = peer.call(json!({ "type": "scan_read", "operation": "eligible_projects", "generation": GENERATION }));
            super::catalogue::retained(peer, &read);
            let page = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"], "offset": 0 }));
            peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
            page["records"].clone()
        };
        use crate::persistence::browsing::tag::{ADOPTING, SCANNED};
        assert_eq!(told(), json!([[ADOPTING, 1]]));
        fixture
            .application()
            .execute_batch(
                r#"INSERT INTO app_meta VALUES ('project_ownership.adoption.v1', '{"version":1,"phase":"completed","cursor":7,"upperBound":7,
                    "counts":{"bound":0,"adopted":0,"completed":0,"notRequired":0,"retryable":0,"recoveryRequired":1}}')"#,
            )
            .unwrap();
        assert_eq!(told(), json!([[SCANNED, 7]]), "one it left unresolved does not hold back the others");
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}
