//! Through the actual transport, acceptance boundary, engine, write owner and
//! authentication owner: the settings are read under their request's own
//! authority, without CSRF evidence and only for the project it names, and
//! changed only with that evidence; and every kind of catalogue read is one
//! the transport takes, bound to what it names.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;

fn settings_read(subject: Option<&str>, held: &Held) -> Value {
    let mut request = json!({ "type": "catalogue_settings", "read": "application", "query": {} });
    if let Some(subject) = subject {
        request["subject"] = subject.into();
    }
    under(request, held)
}

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

#[test]
fn every_kind_of_catalogue_read_reaches_the_catalogue_bound_to_its_subject() {
    let fixture = fixture(&[]);
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, _) = peer.operator();
        let read = || evidence(&token, "", "");
        for kind in crate::catalogue::REQUESTS {
            let (result, held) = peer.authorize(for_read(kind, "no such read", None), read());
            assert_eq!(result["outcome"], "authorized", "{result}");
            let refused = peer.call(under(json!({ "type": kind, "read": "no such read", "query": {} }), &held));
            assert_eq!(refused["message"], json!(format!("\"{kind}\" has no read \"no such read\"")), "{refused}");
            peer.release(&held, "consumed");
        }
        let preset = || json!({ "type": "catalogue_processing", "read": "preset", "subject": "preset:3", "query": {} });
        let (_, held) = peer.authorize(for_read("catalogue_processing", "preset", Some("preset:4")), read());
        assert_eq!(error(&peer.call(under(preset(), &held))), "authority_mismatch");
        let (_, held) = peer.authorize(for_read("catalogue_processing", "preset", Some("preset:3")), read());
        let accepted = peer.call(under(preset(), &held));
        assert_eq!(retained(peer, &accepted), 0, "{accepted}");
        peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));

        let contents = || json!({ "type": "catalogue_books", "read": "contents", "subject": "book:3", "query": {} });
        for (read_as, subject) in [("contents", "book:4"), ("book", "book:3"), ("contents", "chapter:3")] {
            let (_, held) = peer.authorize(for_read("catalogue_books", read_as, Some(subject)), read());
            assert_eq!(error(&peer.call(under(contents(), &held))), "authority_mismatch", "{read_as} {subject}");
        }
        let (_, held) = peer.authorize(for_read("catalogue_books", "contents", Some("book:3")), read());
        let accepted = peer.call(under(contents(), &held));
        assert!(retained(peer, &accepted) > 0, "{accepted}");
        peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    fixture.finish();
}

/// A page's read of a project's primary image needs no CSRF evidence and
/// tells of its own project alone; clearing one needs that evidence twice, to
/// submit the change and to tell what it is.
#[test]
fn a_primary_image_is_read_for_its_project_and_cleared_only_with_csrf_evidence() {
    let fixture = fixture(&[]);
    fixture
        .application()
        .execute_batch(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes) VALUES (70, 7, 'a.png', 'a.png', 'png', 'image/png', 1);
             INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (7, 70, 'manual');",
        )
        .unwrap();
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let selections = || fixture.application().query_row("SELECT COUNT(*) FROM project_primary_images", [], |row| row.get::<_, i64>(0)).unwrap();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        let read = || evidence(&token, "", "");
        for (kind, name, subject, query, other) in [
            ("catalogue_projects", "primary_image", Some("project:7"), json!({}), Some("project:8")),
            ("catalogue_projects", "categories", Some("project:7"), json!({}), Some("project:8")),
            ("catalogue_assets", "named", None, json!({ "assets": [70] }), Some("project:7")),
        ] {
            let mut request = json!({ "type": kind, "read": name, "query": query });
            if let Some(subject) = subject {
                request["subject"] = subject.into();
            }
            assert_eq!(error(&peer.call(request.clone())), "authority_required", "{name}");
            let (_, held) = peer.authorize(for_read(kind, name, other), read());
            assert_eq!(error(&peer.call(under(request.clone(), &held))), "authority_mismatch", "{name}");
            let (_, held) = peer.authorize(for_read(kind, name, subject), read());
            let accepted = peer.call(under(request, &held));
            assert!(retained(peer, &accepted) > 0, "{accepted}");
            peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
        }

        let mut submitting = for_submit(1);
        submitting["target_kind"] = crate::changes::KIND.into();
        submitting["target_project"] = crate::changes::GRANT.into();
        let (denied, held) = peer.authorize(submitting.clone(), read());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        let (_, held) = peer.authorize(submitting, write());
        let job = json!({ "kind": crate::changes::KIND, "project": crate::changes::GRANT });
        let accepted = peer.call(under(json!({ "type": "job_submit", "submission": 1, "job": job }), &held));
        peer.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap(), accepted["owner"].as_str().unwrap().to_owned());

        let specification = json!({ "operation": "clear_primary_image", "project": 7, "asset": 70 }).to_string();
        let gate = crate::archive::tests::waiting_token(engine, id);
        let proceed = json!({
            "type": "job_proceed", "job_id": id, "owner": owner, "token": gate, "offset": 0, "data": specification,
            "specification": { "bytes": specification.len(), "paths": 0 }, "proceed": true,
        });
        let (denied, held) = peer.authorize(for_job("job_proceed", id), read());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        assert_eq!((error(&peer.call(proceed.clone())), selections()), ("authority_required", 1));
        let (_, held) = peer.authorize(for_job("job_proceed", id), write());
        assert_eq!(peer.call(under(proceed, &held))["type"], "job");
        peer.release(&held, "consumed");
        wait_for("the change ends", || {
            engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        assert_eq!(ended["result"][crate::changes::KIND]["applied"], json!({ "changed": true, "project_id": 7 }), "{ended}");
        assert_eq!(selections(), 0);
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}

/// The records of missing assets are removed only by a request that writes:
/// its CSRF evidence is needed to submit the removal and to tell its project,
/// and an authority given for another job tells nothing.
#[test]
fn missing_records_are_removed_only_with_csrf_evidence() {
    let fixture = fixture(&[]);
    fixture
        .application()
        .execute_batch(
            "INSERT INTO assets (id, project_id, relative_path, filename, is_present, missing_since)
                 VALUES (70, 7, 'gone.png', 'gone.png', 0, '2026-01-01'), (71, 7, 'there.png', 'there.png', 1, NULL);",
        )
        .unwrap();
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let records = || fixture.application().query_row("SELECT COUNT(*) FROM assets WHERE project_id = 7", [], |row| row.get::<_, i64>(0)).unwrap();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        let mut submitting = for_submit(1);
        submitting["target_kind"] = crate::changes::KIND.into();
        submitting["target_project"] = crate::changes::GRANT.into();
        for without in [evidence(&token, "", ""), evidence("", "", &csrf)] {
            let (denied, held) = peer.authorize(submitting.clone(), without);
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
        }
        let job = json!({ "type": "job_submit", "submission": 1, "job": { "kind": crate::changes::KIND, "project": crate::changes::GRANT } });
        assert_eq!(error(&peer.call(job.clone())), "authority_required");
        let (_, held) = peer.authorize(submitting, write());
        let accepted = peer.call(under(job, &held));
        peer.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap(), accepted["owner"].as_str().unwrap().to_owned());

        let specification = json!({ "operation": "remove_missing_assets", "project": 7 }).to_string();
        let proceed = json!({
            "type": "job_proceed", "job_id": id, "owner": owner, "token": crate::archive::tests::waiting_token(engine, id), "offset": 0,
            "data": specification, "specification": { "bytes": specification.len(), "paths": 0 }, "proceed": true,
        });
        let (denied, held) = peer.authorize(for_job("job_proceed", id), evidence(&token, "", ""));
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
        let (_, held) = peer.authorize(for_job("job_proceed", id + 1), write());
        assert_eq!(error(&peer.call(under(proceed.clone(), &held))), "authority_mismatch");
        assert_eq!(records(), 2);

        let (_, held) = peer.authorize(for_job("job_proceed", id), write());
        assert_eq!(peer.call(under(proceed, &held))["type"], "job");
        peer.release(&held, "consumed");
        wait_for("the change ends", || {
            engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        assert_eq!(ended["result"][crate::changes::KIND]["applied"]["removed"]["count"], json!(1), "{ended}");
        assert_eq!(records(), 1);
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}

#[test]
fn settings_are_read_without_csrf_evidence_and_changed_only_with_it() {
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        let read = || evidence(&token, "", "");

        let mut bare = settings_read(None, &Held { auth_id: 1, owner: "1".to_owned() });
        for name in ["authority", "authority_owner"] {
            bare.as_object_mut().unwrap().remove(name);
        }
        assert_eq!(error(&peer.call(bare)), "authority_required");
        // Bound to the project, and to its own kind of read.
        for target in [for_read("catalogue_settings", "application", None), for_read("catalogue_options", "application", Some("project:7"))] {
            let (result, held) = peer.authorize(target, read());
            assert_eq!(result["outcome"], "authorized", "{result}");
            let refused = peer.call(settings_read(Some("project:7"), &held));
            assert_eq!(error(&refused), "authority_mismatch", "{refused}");
        }
        let (_, held) = peer.authorize(for_read("catalogue_settings", "application", Some("project:7")), read());
        let accepted = peer.call(settings_read(Some("project:7"), &held));
        assert!(retained(peer, &accepted) > 0);
        peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));

        let mut submitting = for_submit(1);
        submitting["target_kind"] = crate::changes::KIND.into();
        submitting["target_project"] = crate::changes::GRANT.into();
        let (denied, held) = peer.authorize(submitting.clone(), read());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        let (_, held) = peer.authorize(submitting, write());
        let job = json!({ "kind": crate::changes::KIND, "project": crate::changes::GRANT });
        let accepted = peer.call(under(json!({ "type": "job_submit", "submission": 1, "job": job }), &held));
        peer.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap(), accepted["owner"].as_str().unwrap().to_owned());

        let specification = json!({ "operation": "set_nsfw_filter", "enabled": true }).to_string();
        let gate = crate::archive::tests::waiting_token(engine, id);
        let proceed = json!({
            "type": "job_proceed", "job_id": id, "owner": owner, "token": gate, "offset": 0, "data": specification,
            "specification": { "bytes": specification.len(), "paths": 0 }, "proceed": true,
        });
        let (denied, held) = peer.authorize(for_job("job_proceed", id), read());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        assert_eq!(error(&peer.call(proceed.clone())), "authority_required");
        let stored = "SELECT COUNT(*) FROM app_meta WHERE key = 'nsfw_filter.enabled'";
        assert_eq!(fixture.application().query_row(stored, [], |row| row.get::<_, i64>(0)).unwrap(), 0);

        let (_, held) = peer.authorize(for_job("job_proceed", id), write());
        assert_eq!(peer.call(under(proceed, &held))["type"], "job");
        peer.release(&held, "consumed");
        wait_for("the change ends", || {
            engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        assert_eq!(ended["result"][crate::changes::KIND]["applied"]["changed"], json!(true), "{ended}");
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}
