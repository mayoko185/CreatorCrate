//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: a deleted Page is its requester's alone, whoever a request
//! says it is of. Reads of the Notes need no CSRF evidence and write nothing;
//! every change needs its request's own.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::*;

const STRANGER: &str = "3333333333333333333333333333333333333333333333333333333333333333";

pub(super) fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = held.owner.clone().into();
    request
}

impl Peer {
    /// The owner key of the Pages the session of `token` deletes.
    fn deleted_pages_owner(&mut self, token: &str) -> String {
        let begun = self.call(json!({
            "type": "auth_begin", "operation": "page_undo", "step": "owner",
            "inputs": { "session": inline(&units(token)), "visitor": { "value": "absent" }, "submitted": { "value": "absent" } },
        }));
        let held = Held::of(&begun);
        let result = self.result(&held);
        self.release(&held, "consumed");
        result["owner_key"].as_str().unwrap_or_else(|| panic!("{result}")).to_owned()
    }

    /// The outcome of one change with `specification`.
    pub(super) fn change(&mut self, engine: &Engine, submission: u64, specification: &Value, inputs: &Value) -> Value {
        let mut submitting = for_submit(submission);
        submitting["target_kind"] = crate::changes::KIND.into();
        submitting["target_project"] = crate::changes::GRANT.into();
        let (_, held) = self.authorize(submitting, inputs.clone());
        let job = json!({ "kind": crate::changes::KIND, "project": crate::changes::GRANT });
        let accepted = self.call(under(json!({ "type": "job_submit", "submission": submission, "job": job }), &held));
        assert_eq!(accepted["type"], "job", "{accepted}");
        self.release(&held, "consumed");
        let (id, owner) = (accepted["job_id"].as_u64().unwrap(), accepted["owner"].clone());
        let (_, held) = self.authorize(for_job("job_proceed", id), inputs.clone());
        let gate = crate::archive::tests::waiting_token(engine, id);
        let data = specification.to_string();
        let proceeded = self.call(under(
            json!({
                "type": "job_proceed", "job_id": id, "owner": owner, "token": gate, "offset": 0, "data": data,
                "specification": { "bytes": data.len(), "paths": 0 }, "proceed": true,
            }),
            &held,
        ));
        assert_eq!(proceeded["type"], "job", "{proceeded}");
        self.release(&held, "consumed");
        wait_for("the change ends", || {
            engine.status(id).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        let ended = self.call(json!({ "type": "job_query", "job_id": id, "owner": owner }));
        self.call(json!({ "type": "job_release", "job_id": id, "owner": owner }));
        ended["result"][crate::changes::KIND].clone()
    }

    /// The bytes of what the read `read` of `subject` tells.
    fn notes_read(&mut self, read: &str, subject: Option<&str>, query: Value, inputs: &Value) -> u64 {
        let (authorized, held) = self.authorize(for_read("catalogue_notes", read, subject), inputs.clone());
        assert_eq!((&authorized["outcome"], &authorized["write"]), (&json!("authorized"), &json!(false)), "{authorized}");
        let mut request = json!({ "type": "catalogue_notes", "read": read, "query": query });
        if let Some(subject) = subject {
            request["subject"] = subject.into();
        }
        let accepted = self.call(under(request, &held));
        self.release(&held, "consumed");
        assert_eq!(accepted["state"], "pending", "{accepted}");
        let bytes = retained(self, &accepted);
        self.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
        bytes
    }
}

#[test]
fn a_deleted_page_is_told_and_restored_only_to_whom_deleted_it() {
    let fixture = fixture(&[]);
    fixture
        .application()
        .execute_batch(
            "INSERT INTO notes (id, book_id, title, content) VALUES (30, 3, 'Page', 'text');
             INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (3, 'page', 30, 0);",
        )
        .unwrap();
    let there = || fixture.application().query_row("SELECT COUNT(*) FROM notes", [], |row| row.get::<_, i64>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = jobs.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let (write, read) = (evidence(&token, "", &csrf), evidence(&token, "", ""));
        let owner = peer.deleted_pages_owner(&token);
        let deletion = "a".repeat(64);

        // Work is accepted only with the request's own CSRF evidence.
        let (denied, held) = peer.authorize(for_submit(1), read.clone());
        assert_eq!(denied["outcome"], "denied", "{denied}");
        peer.release(&held, "received");

        let delete = |owner_key: &str| json!({ "operation": "delete_page", "page": 30, "deletion": deletion, "owner_key": owner_key });
        let refused = peer.change(engine, 1, &delete(STRANGER), &write);
        assert_eq!((&refused["outcome"], &refused["refusal"]), (&json!("refused"), &json!("UNDO_UNAVAILABLE")), "{refused}");
        assert_eq!(there(), 1);
        let deleted = peer.change(engine, 2, &delete(&owner), &write);
        assert_eq!(deleted["outcome"], "committed", "{deleted}");
        assert_eq!((there(), &deleted["applied"]["record"]["title"]), (0, &json!("Page")));

        let one = |owner_key: &str| json!({ "deletion": deletion, "owner_key": owner_key });
        assert!(peer.notes_read("deletion", None, one(&owner), &read) > 0);
        assert!(peer.notes_read("deletions", Some("book:3"), json!({ "owner_key": owner }), &read) > 0);
        // Another's, though the receipt is that other's in the database.
        fixture.application().execute("UPDATE note_deletion_snapshots SET owner_key = ?1", [STRANGER]).unwrap();
        assert_eq!(peer.notes_read("deletion", None, one(STRANGER), &read), 0);
        assert_eq!(peer.notes_read("deletions", Some("book:3"), json!({ "owner_key": STRANGER }), &read), 0);
        assert_eq!(peer.notes_read("deletion", None, one(&owner), &read), 0);
        let undo = |owner_key: &str| {
            json!({ "operation": "undo_deletion", "deletion": deletion, "owner_key": owner_key, "page": 30, "expires_at": deleted["applied"]["expires_at"] })
        };
        for (at, owner_key) in [STRANGER, &owner].into_iter().enumerate() {
            let refused = peer.change(engine, 3 + at as u64, &undo(owner_key), &write);
            assert_eq!(refused["refusal"], "UNDO_UNAVAILABLE", "{refused}");
        }
        fixture.application().execute("UPDATE note_deletion_snapshots SET owner_key = ?1", [&owner]).unwrap();
        let restored = peer.change(engine, 5, &undo(&owner), &write);
        assert_eq!((&restored["outcome"], there()), (&json!("committed"), 1), "{restored}");

        // A read of one Page opens no other.
        let (_, held) = peer.authorize(for_read("catalogue_notes", "note", Some("note:30")), read.clone());
        let other = peer.call(under(json!({ "type": "catalogue_notes", "read": "note", "subject": "note:31", "query": {} }), &held));
        assert_eq!(error(&other), "authority_mismatch", "{other}");
        peer.release(&held, "received");
        let bare = peer.call(json!({ "type": "catalogue_notes", "read": "notes", "query": {} }));
        assert_eq!(error(&bare), "authority_required", "{bare}");
    });
    assert_eq!(code, 0, "{diagnostics}");
}

/// Reading what has expired leaves it there: only a change removes it.
#[test]
fn no_read_of_the_notes_writes() {
    let fixture = fixture(&[]);
    fixture
        .application()
        .execute_batch(&format!(
            "INSERT INTO notes (id, book_id, title) VALUES (30, 3, 'Page');
             INSERT INTO note_deletion_snapshots VALUES ('{}', '{STRANGER}', 9, 3, NULL, 0, 1, NULL, 1, '{{}}');",
            "a".repeat(64)
        ))
        .unwrap();
    let watcher = fixture.application();
    let version = || watcher.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0)).unwrap();
    let before = version();
    let jobs = fixture.jobs();
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, _) = peer.operator();
        let read = evidence(&token, "", "");
        let owner = peer.deleted_pages_owner(&token);
        for (name, subject, query) in [
            ("note", Some("note:30"), json!({})),
            ("notes", None, json!({ "texts": true })),
            ("notes", Some("book:3"), json!({ "within": true })),
            ("hierarchy", Some("book:3"), json!({})),
            ("related", Some("project:7"), json!({ "texts": true })),
            ("revisions", Some("note:30"), json!({})),
            ("revision", Some("note:30"), json!({ "revision": 1 })),
            ("created", None, json!({ "operations": ["1".repeat(32)] })),
            ("deletion", None, json!({ "deletion": "a".repeat(64), "owner_key": owner })),
            ("deletions", Some("book:3"), json!({ "owner_key": owner })),
        ] {
            peer.notes_read(name, subject, query, &read);
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(version(), before, "another connection wrote");
}
