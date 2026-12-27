//! Through the actual transport, acceptance boundary and read service: a
//! catalogue read is accepted only under its request's own authority for
//! exactly that read and subject, and its retained result is delivered only
//! to the owner its acceptance issued.

use super::issuance::fixture;
use super::*;

/// An authorization of `action` for the read `read` of `subject`.
pub(super) fn for_read(action: &str, read: &str, subject: Option<&str>) -> Value {
    let mut target = json!({ "action": action, "target_kind": read });
    if let Some(subject) = subject {
        target["target_project"] = subject.into();
    }
    target
}

fn asset_ids(authority: Option<&Held>) -> Value {
    let mut request = json!({ "type": "catalogue_assets", "read": "ids", "subject": "project:7", "query": {} });
    if let Some(held) = authority {
        request["authority"] = held.auth_id.into();
        request["authority_owner"] = held.owner.clone().into();
    }
    request
}

/// The size of read `read`'s retained result, once it is complete.
pub(super) fn retained(peer: &mut Peer, read: &Value) -> u64 {
    for _ in 0..500 {
        let reply = peer.call(json!({ "type": "read_query", "read_id": read["read_id"], "owner": read["owner"] }));
        match reply["state"].as_str() {
            Some("completed") => {
                assert_eq!(reply["result"]["delivery"], "paged", "{reply}");
                return reply["result"]["bytes"].as_u64().unwrap();
            }
            Some("pending") => thread::sleep(Duration::from_millis(5)),
            _ => panic!("{reply}"),
        }
    }
    panic!("the read never completed");
}

fn page(read: &Value, owner: Option<&Value>, offset: u64) -> Value {
    let mut request = json!({ "type": "read_page", "read_id": read["read_id"], "offset": offset });
    if let Some(owner) = owner {
        request["owner"] = owner.clone();
    }
    request
}

#[test]
fn a_catalogue_read_is_its_requests_own_from_acceptance_to_its_last_page() {
    const ASSETS: usize = 30_000;
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    {
        let conn = fixture.application();
        conn.execute_batch("BEGIN").unwrap();
        let mut insert = conn
            .prepare("INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes) VALUES (7, ?1, ?1, 'png', 'image/png', 1)")
            .unwrap();
        for index in 0..ASSETS {
            insert.execute([format!("a{index}.png")]).unwrap();
        }
        drop(insert);
        conn.execute_batch("COMMIT").unwrap();
    }
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, _) = peer.operator();
        // An application read needs no CSRF token, as the page it is for.
        let reading = |peer: &mut Peer, target: Value| {
            let (result, held) = peer.authorize(target, evidence(&token, "", ""));
            assert_eq!(result["outcome"], "authorized", "{result}");
            held
        };

        let bare = peer.call(asset_ids(None));
        assert_eq!(error(&bare), "authority_required", "{bare}");
        // Authority for another project, read or kind of read opens nothing.
        for target in [
            for_read("catalogue_assets", "ids", Some("project:8")),
            for_read("catalogue_assets", "ids", None),
            for_read("catalogue_assets", "context", Some("project:7")),
            for_read("catalogue_projects", "ids", Some("project:7")),
        ] {
            let held = reading(peer, target.clone());
            let refused = peer.call(asset_ids(Some(&held)));
            assert_eq!(error(&refused), "authority_mismatch", "{target}: {refused}");
        }

        let held = reading(peer, for_read("catalogue_assets", "ids", Some("project:7")));
        let read = peer.call(asset_ids(Some(&held)));
        assert_eq!(read["state"], "pending", "{read}");
        // An authorization admits one request only.
        let again = peer.call(asset_ids(Some(&held)));
        assert_eq!(error(&again), "authentication_state", "{again}");
        let bytes = retained(peer, &read);
        assert!(bytes > 2 * 65_408, "{bytes}");

        let held = reading(peer, for_read("catalogue_assets", "ids", Some("project:7")));
        let other = peer.call(asset_ids(Some(&held)));
        retained(peer, &other);
        // No page without its owner, with another read's, or of a number.
        for (owner, refusal) in [(None, "owner_required"), (Some(&other["owner"]), "owner_mismatch"), (Some(&json!("7")), "owner_unknown")] {
            let refused = peer.call(page(&read, owner, 0));
            assert_eq!(error(&refused), refusal, "{refused}");
        }
        let skipped = peer.call(page(&read, Some(&read["owner"]), 5));
        assert_eq!(error(&skipped), "read_page_invalid", "{skipped}");
        let malformed = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"] }));
        assert_eq!(error(&malformed), "malformed_message", "{malformed}");

        // A revoking transition refuses authority resolved before it, while
        // the accepted read stays its owner's to its last page.
        let earlier = reading(peer, for_read("catalogue_assets", "ids", Some("project:7")));
        let logout = peer.complete("logout", json!({ "token": inline(&units(&token)) }));
        assert_eq!(logout["outcome"], "logged_out", "{logout}");
        let stale = peer.call(asset_ids(Some(&earlier)));
        assert_eq!(error(&stale), "authority_stale", "{stale}");

        let (mut offset, mut ids, mut pages) = (0, 0, 0);
        while offset < bytes {
            let reply = peer.call(page(&read, Some(&read["owner"]), offset));
            assert_eq!((&reply["type"], &reply["offset"]), (&json!("read_page"), &json!(offset)), "{reply}");
            assert!(serde_json::to_vec(&reply["records"]).unwrap().len() <= 65_408);
            assert!(serde_json::to_vec(&reply).unwrap().len() <= MAX_MESSAGE_BYTES);
            ids += reply["records"].as_array().unwrap().len();
            offset = reply["next"].as_u64().unwrap();
            pages += 1;
        }
        assert_eq!((offset, ids), (bytes, ASSETS));
        assert_eq!(pages, bytes.div_ceil(65_407), "whole pages but the last");
        let past = peer.call(page(&read, Some(&read["owner"]), bytes));
        assert_eq!(error(&past), "read_page_invalid", "{past}");
        for read in [&read, &other] {
            let released = peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
            assert_eq!(released["state"], "released", "{released}");
            let gone = peer.call(page(read, Some(&read["owner"]), 0));
            assert_eq!(error(&gone), "owner_unknown", "{gone}");
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    drop(jobs);
    wait_for("every reservation returned", || fixture.world.units() == baseline);
    fixture.finish();
}
