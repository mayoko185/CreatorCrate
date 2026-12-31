//! Through the actual transport, acceptance boundary, engine, write owner and
//! authentication owner: a keyed creation from its ticket to its receipt, and
//! what its owner reads and closes. Every step is accepted only under its
//! request's own authority: state changes with CSRF evidence, reads without.

use base64::Engine as _;

use super::issuance::{expected, fixture};
use super::*;
use crate::authentication::security::{Capability, Security};
use crate::changes::Intent;
use crate::persistence::creation::{CHAPTER_CREATE, PAGE_CREATE, PROJECT_NOTE_CREATE, TAG_CREATE};

type Named = (&'static str, &'static str);

fn members((operation_type, scope): Named, more: Value) -> Value {
    let mut members = json!({ "operation_type": operation_type, "scope": scope });
    for (name, value) in more.as_object().unwrap() {
        members[name] = value.clone();
    }
    members
}

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

impl Peer {
    /// The answer of the read `kind` naming `named`, its authority resolved
    /// from `inputs` for `target`.
    fn owned_read(&mut self, kind: &str, target: Value, named: Value, inputs: Value) -> Value {
        let mut authorizing = json!({ "action": kind, "operation_type": named["operation_type"], "target_scope": named["scope"] });
        for (name, value) in target.as_object().unwrap() {
            authorizing[name] = value.clone();
        }
        let (result, held) = self.authorize(authorizing, inputs);
        assert_eq!(result["outcome"], "authorized", "{result}");
        let mut request = named;
        request["type"] = kind.into();
        let accepted = self.call(under(request, &held));
        self.release(&held, "consumed");
        if accepted["type"] == "error" {
            return accepted;
        }
        for _ in 0..500 {
            let reply = self.call(json!({ "type": "read_query", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
            match reply["state"].as_str() {
                Some("completed") => return reply["result"].clone(),
                Some("pending") => thread::sleep(Duration::from_millis(5)),
                _ => return reply,
            }
        }
        panic!("the read never completed");
    }
}

#[test]
fn a_keyed_creation_and_its_owners_view_of_it_are_accepted_only_under_their_own_authority() {
    let intent = Intent::Tag { name: "Delta".to_owned() };
    accepted_only_under_its_own_authority((TAG_CREATE, "tags"), &intent, &json!({ "name": "Delta" }), "display_name");
}

/// Its scope names the Book it is for, and its fingerprint is of the title as
/// it was submitted, not as it is stored.
#[test]
fn a_keyed_chapter_is_accepted_only_for_the_book_its_scope_names() {
    let intent = Intent::Chapter { title: " Delta ".to_owned() };
    accepted_only_under_its_own_authority((CHAPTER_CREATE, "book:3"), &intent, &json!({ "title": " Delta " }), "title");
}

/// The sets of what a Page is connected to are fingerprinted in the order of
/// their members' digits, whatever order they were sent in.
#[test]
fn a_keyed_page_is_accepted_only_as_its_whole_payload_was_bound() {
    let content = "# Text\r\n\u{1f984}".to_owned();
    let submitted = json!({ "title": " Delta ", "content": content, "projectIds": [7], "assetIds": [] });
    let intent = Intent::Page { title: " Delta ".to_owned(), content: content.clone(), projects: vec![7], assets: vec![] };
    accepted_only_under_its_own_authority((PAGE_CREATE, "book:3"), &intent, &submitted, "title");
    let submitted = json!({ "bookId": 3, "chapterId": null, "title": " Delta ", "content": content, "assetIds": [] });
    let intent = Intent::ProjectNote { book: Some(3), chapter: None, title: " Delta ".to_owned(), content, assets: vec![] };
    accepted_only_under_its_own_authority((PROJECT_NOTE_CREATE, "project:7"), &intent, &submitted, "title");
}

fn accepted_only_under_its_own_authority(named: Named, intent: &Intent, submitted: &Value, told_as: &str) {
    let (operation_type, scope) = named;
    let members = |more: Value| members(named, more);
    let fixture = fixture(&[]);
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let engine = &fixture.world.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let write = || evidence(&token, "", &csrf);
        let read = || evidence(&token, "", "");
        let issue = |peer: &mut Peer, submission: u64| {
            let (_, accepted, held) = peer.issuance("creation_issue", submission, &members(json!({ "issuance": "ordinary" })), write());
            peer.release(&held, "consumed");
            peer.delivered(engine, &accepted)
        };
        let ticket = issue(peer, 1);
        let text = |of: &Value, name: &str| of[name].as_str().unwrap().to_owned();
        let (operation, generation) = (text(&ticket, "operation_id"), text(&ticket, "generation"));
        let deadline = ticket["admission_deadline"].as_i64().unwrap();
        let (owner_key, _) = expected(operation_type, scope, &operation, &generation, deadline, Capability::Deliver);
        let canonical = intent.canonical(crate::persistence::creation::Kind::of(operation_type, scope).unwrap());
        let bytes = base64::engine::general_purpose::STANDARD.decode(&canonical).unwrap();
        let keys = Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
        let fingerprint = keys.canonical_fingerprint(operation_type, &bytes).unwrap().hex();
        let specification = json!({
            "operation": "create",
            "claims": {
                "operation_id": operation, "generation": generation, "owner_key": owner_key, "operation_type": operation_type,
                "target_scope": scope, "admission_deadline": deadline, "capability": "deliver",
            },
            "fingerprint": { "version": 1, "digest": fingerprint },
            "intent": submitted,
        })
        .to_string();

        // New work is a state change: nothing is accepted without CSRF.
        let mut submitting = for_submit(2);
        submitting["target_kind"] = crate::changes::KIND.into();
        submitting["target_project"] = crate::changes::GRANT.into();
        let refused = |peer: &mut Peer, target: Value, inputs: Value| {
            let (denied, held) = peer.authorize(target, inputs);
            assert_ne!(denied["outcome"], "authorized", "{denied}");
            peer.release(&held, "received");
        };
        refused(peer, submitting.clone(), read());
        let job = json!({ "kind": crate::changes::KIND, "project": crate::changes::GRANT });
        let (_, held) = peer.authorize(submitting, write());
        let accepted = peer.call(under(json!({ "type": "job_submit", "submission": 2, "job": job }), &held));
        assert_eq!(accepted["type"], "job", "{accepted}");
        peer.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap(), text(&accepted, "owner"));

        // Its creation authority: the ticket and the canonical intent.
        let creating = |canonical: &str, slug: &str| {
            let mut inputs = write();
            for (name, value) in [
                ("ticket", ticket["ticket"].as_str().unwrap()),
                ("operation_type", operation_type),
                ("target_scope", scope),
                ("display_name", canonical),
                ("directory_slug", slug),
            ] {
                inputs[name] = if value.is_empty() { declared(&[]) } else { inline(&units(value)) };
            }
            inputs
        };
        for (canonical, slug) in [("not an intent", ""), (canonical.as_str(), "slug")] {
            refused(peer, for_job("job_proceed", id), creating(canonical, slug));
        }
        let (authorized, held) = peer.authorize(for_job("job_proceed", id), creating(&canonical, ""));
        assert_eq!((&authorized["outcome"], &authorized["creation"]), (&json!("authorized"), &json!(true)), "{authorized}");
        let gate = crate::archive::tests::waiting_token(engine, id);
        let proceeded = peer.call(under(
            json!({
                "type": "job_proceed", "job_id": id, "owner": owner, "token": gate, "offset": 0, "data": specification,
                "specification": { "bytes": specification.len(), "paths": 0 }, "proceed": true,
            }),
            &held,
        ));
        assert_eq!(proceeded["type"], "job", "{proceeded}");
        peer.release(&held, "consumed");
        wait_for("the change ends", || {
            engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = peer.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        let keyed = &ended["result"][crate::changes::KIND]["keyed"];
        assert_eq!((&keyed["disposition"], &keyed["result"]["entity"][told_as]), (&json!("committed"), &json!("Delta")), "{ended}");
        peer.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));

        // Only now: a type may allow one unresolved ticket at a time.
        let unused = issue(peer, 3);

        // The owner's reads need no CSRF, and are bound to what they name.
        let status = |peer: &mut Peer, target: &str, named: &str| {
            peer.owned_read(
                "creation_status",
                json!({ "target_operation": target }),
                members(json!({ "operation_id": named })),
                read(),
            )
        };
        let standing = status(peer, &operation, &operation);
        assert_eq!((&standing["standing"]["disposition"], &standing["standing"]["result"]["state"]), (&json!("committed"), &json!("available")));
        let other = text(&unused, "operation_id");
        assert_eq!(error(&status(peer, &operation, &other)), "authority_mismatch");
        assert_eq!(status(peer, &"0".repeat(32), &"0".repeat(32))["standing"], Value::Null);
        let listed = peer.owned_read("creation_list", json!({}), members(json!({ "limit": 20 })), read());
        assert_eq!(listed["counts"], json!({ "accepted": 0, "unused": 1 }), "{listed}");
        let told: Vec<&str> = listed["operations"].as_array().unwrap().iter().map(|one| one["operation_id"].as_str().unwrap()).collect();
        assert_eq!(told, [other.as_str(), operation.as_str()]);
        assert!(!listed.to_string().contains(&owner_key), "an owner key is never told");
        // Of a type whose creations a job of its own completes there are none
        // here; of a type that no creation has nothing is listed at all.
        let mut foreign = members(json!({ "limit": 20 }));
        foreign["operation_type"] = "projects.asset-category.disabled.create".into();
        foreign["scope"] = "project:7:asset-categories".into();
        let listed = peer.owned_read("creation_list", json!({}), foreign.clone(), read());
        assert_eq!((&listed["operations"], &listed["counts"]), (&json!([]), &json!({ "accepted": 0, "unused": 0 })), "{listed}");
        foreign["operation_type"] = "projects.asset-category.create".into();
        let refused = peer.owned_read("creation_list", json!({}), foreign, read());
        assert_eq!(error(&refused), "unsupported_type");

        // Closing is a state change of the owner's own operation.
        let named = members(json!({ "operation_id": other }));
        let (denied, held) = peer.authorize_issuance("creation_close", 4, &named, read());
        assert_ne!(denied["outcome"], "authorized", "{denied}");
        peer.release(&held, "received");
        for (submission, expected) in [(4, "closed"), (5, "unchanged")] {
            let (_, accepted, held) = peer.issuance("creation_close", submission, &named, write());
            peer.release(&held, "consumed");
            let job = Peer::ended(engine, &accepted);
            let ended = peer.call(json!({ "type": "job_query", "job_id": job, "owner": accepted["owner"] }));
            assert_eq!(ended["result"]["creation_close"]["outcome"], expected, "{ended}");
            peer.call(json!({ "type": "job_release", "job_id": job, "owner": accepted["owner"] }));
        }

        // Authority of a session that has ended opens nothing more.
        let (_, earlier) = peer.authorize(
            json!({ "action": "creation_list", "operation_type": operation_type, "target_scope": scope }),
            read(),
        );
        peer.complete("logout", json!({ "token": inline(&units(&token)) }));
        let mut request = members(json!({ "limit": 20 }));
        request["type"] = "creation_list".into();
        assert_eq!(error(&peer.call(under(request, &earlier))), "authority_stale");
        peer.release(&earlier, "consumed");
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fixture.world.units() == baseline);
    fixture.finish();
}
