//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: a helper's requests are accepted under the capability they
//! present and nothing else, and that capability opens nothing else.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;
use crate::authentication::admission::CapabilityDigest;

const SESSION: &str = "0b0e5a64-0000-4000-8000-000000000001";

fn mark(mark: char) -> String {
    mark.to_string().repeat(43)
}

fn digest(token: &str) -> String {
    CapabilityDigest::of(token).unwrap().hex()
}

fn for_change(submission: u64, change: &str, session: Option<&str>) -> Value {
    let mut target = json!({ "action": "helper_change", "target_submission": submission, "target_kind": change });
    if let Some(session) = session {
        target["target_project"] = session.into();
    }
    target
}

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

fn change(submission: u64, change: &str, more: Value) -> Value {
    let mut request = json!({ "type": "helper_change", "submission": submission, "change": change });
    for (name, value) in more.as_object().unwrap() {
        request[name] = value.clone();
    }
    request
}

impl Peer {
    /// What the accepted change came to.
    fn changed(&mut self, accepted: &Value) -> Value {
        for _ in 0..500 {
            let reply = self.call(json!({ "type": "job_query", "job_id": accepted["job_id"], "owner": accepted["owner"] }));
            if matches!(reply["state"].as_str(), Some("succeeded" | "failed")) {
                self.call(json!({ "type": "job_release", "job_id": accepted["job_id"], "owner": accepted["owner"] }));
                return reply["result"]["helper_change"].clone();
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the change never ended: {accepted}");
    }

    fn held(&mut self, target: Value, inputs: Value) -> Held {
        let (result, held) = self.authorize(target.clone(), inputs);
        assert_eq!(result["outcome"], "authorized", "{target}: {result}");
        held
    }
}

/// The code of a read that told a refusal and nothing else.
fn refusal(peer: &mut Peer, read: &Value) -> String {
    retained(peer, read);
    let told = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"], "offset": 0 }));
    peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
    assert_eq!((told["records"].as_array().unwrap().len(), told["records"][0][0].as_u64()), (1, Some(130)), "{told}");
    told["records"][0][1].as_str().unwrap().to_owned()
}

#[test]
fn a_capability_opens_the_helpers_two_requests_and_no_other() {
    let fixture = fixture(&[]);
    let (intent, token) = (mark('i'), mark('t'));
    fixture
        .application()
        .execute_batch(&format!(
            "INSERT INTO releases (id, project_id, title, published_date) VALUES (5, 7, 'r', '2026-01-01');
             INSERT INTO social_prep_sessions (id, release_id, kind, state, intent_hash, expires_at)
                 VALUES ('{SESSION}', 5, 'initial', 'issued', '{}', '2099-01-01 00:00:00');
             INSERT INTO release_social_platforms (release_id, platform, session_id) VALUES (5, 'x', '{SESSION}');",
            digest(&intent)
        ))
        .unwrap();
    let baseline = fixture.world.units();
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (operator, csrf) = peer.operator();
        let subject = format!("session:{SESSION}");
        let status = json!({ "type": "helper_read", "read": "status", "subject": subject, "query": {} });
        let redeeming = |submission| change(submission, "redeem", json!({ "token_digest": digest(&token) }));

        // Nothing without an authorization, and none for what is no capability.
        assert_eq!(error(&peer.call(status.clone())), "authority_required");
        assert_eq!(error(&peer.call(redeeming(1))), "authority_required");
        for wrong in ["", "short", &format!("{}+", "a".repeat(42))] {
            let (denied, held) = peer.authorize(for_read("helper_read", "status", Some(&subject)), evidence(wrong, "", ""));
            assert_eq!((&denied["outcome"], &denied["code"]), (&json!("denied"), &json!("capability_invalid")), "{wrong}: {denied}");
            peer.release(&held, "surrendered");
        }

        // A session's token is written as a capability is, but is none.
        let held = peer.held(for_read("helper_read", "status", Some(&subject)), evidence(&operator, "", ""));
        let read = peer.call(under(status.clone(), &held));
        peer.release(&held, "consumed");
        assert_eq!(refusal(peer, &read), "token_invalid");

        // A capability is nobody's session: every other action refuses it.
        for target in [
            for_read("catalogue_releases", "list", None),
            for_read("catalogue_settings", "application", None),
            for_job("job_query", 1),
            { let mut target = for_submit(1); target["target_kind"] = crate::changes::KIND.into(); target },
        ] {
            let (denied, held) = peer.authorize(target.clone(), evidence(&token, "", ""));
            assert_eq!(denied["outcome"], "denied", "{target}: {denied}");
            peer.release(&held, "surrendered");
        }
        // And the operator's authority, CSRF evidence and all, is none here:
        // whatever authorizes these is only ever read as a capability.
        let operators = peer.held(for_read("catalogue_releases", "list", None), evidence(&operator, "", &csrf));
        assert_eq!(error(&peer.call(under(status.clone(), &operators))), "authority_mismatch");
        peer.release(&operators, "surrendered");
        let helpers = peer.held(for_read("helper_read", "status", Some(&subject)), evidence(&token, "", ""));
        let list = json!({ "type": "catalogue_releases", "read": "status", "subject": subject, "query": {} });
        assert_eq!(error(&peer.call(under(list, &helpers))), "authority_mismatch");
        peer.release(&helpers, "surrendered");

        // Bound to the submission, to what is changed and to the session named.
        let more = json!({ "session": SESSION, "platform": "x" });
        for target in [for_change(2, "posted", Some(SESSION)), for_change(1, "link", Some(SESSION)), for_change(1, "posted", Some("other")), for_change(1, "posted", None)] {
            let held = peer.held(target.clone(), evidence(&token, "", ""));
            assert_eq!(error(&peer.call(under(change(1, "posted", more.clone()), &held))), "authority_mismatch", "{target}");
            peer.release(&held, "surrendered");
        }

        // The intent redeems its session, once.
        let mut submission = 0;
        let mut helped = |peer: &mut Peer, capability: &str, what: &str, more: Value| {
            submission += 1;
            let target = for_change(submission, what, more["session"].as_str());
            let held = peer.held(target, evidence(capability, "", ""));
            let accepted = peer.call(under(change(submission, what, more), &held));
            peer.release(&held, "consumed");
            assert_eq!(accepted["type"], "job", "{accepted}");
            let told = peer.changed(&accepted);
            let text = told.to_string();
            assert!(!text.contains(&digest(&token)) && !text.contains(&digest(&intent)), "{text}");
            told
        };
        let with = json!({ "token_digest": digest(&token) });
        let wrong = helped(peer, &token, "redeem", with.clone());
        assert_eq!((&wrong["outcome"], &wrong["refusal"]), (&json!("refused"), &json!("invalid_intent")));
        let done = helped(peer, &intent, "redeem", with);
        assert_eq!((&done["outcome"], &done["applied"]["session_id"]), (&json!("committed"), &json!(SESSION)), "{done}");
        let again = helped(peer, &intent, "redeem", json!({ "token_digest": digest(&mark('u')) }));
        assert_eq!(again["refusal"], "invalid_intent");

        // The token reads and reports; the intent, spent, does neither.
        let held = peer.held(for_read("helper_read", "status", Some(&subject)), evidence(&token, "", ""));
        let read = peer.call(under(status.clone(), &held));
        peer.release(&held, "consumed");
        let bytes = retained(peer, &read);
        let told = peer.call(json!({ "type": "read_page", "read_id": read["read_id"], "owner": read["owner"], "offset": 0 }));
        assert_eq!((told["records"][0][0].as_u64(), told["next"].as_u64()), (Some(131), Some(bytes)), "{told}");
        peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
        let report = json!({ "session": SESSION, "platform": "x", "status": "failed", "detail_code": "d", "message": "m" });
        assert_eq!(helped(peer, &intent, "report", report.clone())["refusal"], "token_invalid");
        assert_eq!(helped(peer, &token, "report", report)["applied"]["release_id"], 5);

        // Signing the operator out ends no helper's token, but an authorization
        // resolved before it is no longer current.
        let earlier = peer.held(for_read("helper_read", "status", Some(&subject)), evidence(&token, "", ""));
        peer.complete("logout", json!({ "token": inline(&units(&operator)) }));
        assert_eq!(error(&peer.call(under(status.clone(), &earlier))), "authority_stale");
        peer.release(&earlier, "surrendered");
        let later = peer.held(for_read("helper_read", "status", Some(&subject)), evidence(&token, "", ""));
        let read = peer.call(under(status, &later));
        peer.release(&later, "consumed");
        assert!(retained(peer, &read) > 0);
        peer.call(json!({ "type": "read_release", "read_id": read["read_id"], "owner": read["owner"] }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    let state: String = fixture.application().query_row("SELECT state FROM social_prep_sessions", [], |row| row.get(0)).unwrap();
    assert_eq!(state, "finished");
    drop(jobs);
    wait_for("every reservation returned", || fixture.world.units() == baseline);
    fixture.finish();
}

/// The confirmation of the redemption's commit is lost: attempted again, it
/// finds its own.
#[test]
fn a_redemption_whose_confirmation_was_lost_is_found_redeemed() {
    let fixture = fixture(&[true]);
    let (intent, token) = (mark('i'), mark('t'));
    fixture
        .application()
        .execute_batch(&format!(
            "INSERT INTO releases (id, project_id, title, published_date) VALUES (5, 7, 'r', '2026-01-01');
             INSERT INTO social_prep_sessions (id, release_id, kind, state, intent_hash, expires_at)
                 VALUES ('{SESSION}', 5, 'initial', 'issued', '{}', '2099-01-01 00:00:00');",
            digest(&intent)
        ))
        .unwrap();
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let held = peer.held(for_change(1, "redeem", None), evidence(&intent, "", ""));
        let accepted = peer.call(under(change(1, "redeem", json!({ "token_digest": digest(&token) })), &held));
        peer.release(&held, "consumed");
        let done = peer.changed(&accepted);
        assert_eq!((&done["outcome"], &done["recovered"]), (&json!("committed"), &json!(true)), "{done}");
    });
    assert_eq!(code, 0, "{diagnostics}");
    drop(jobs);
    fixture.finish();
}
