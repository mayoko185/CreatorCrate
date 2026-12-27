//! Through the actual transport, acceptance boundary, engine, write owner and
//! read service: an export is read without CSRF evidence and writes nothing;
//! what a Book previews, its cover and an import are changed only with it.

use super::catalogue::{for_read, retained};
use super::issuance::fixture;
use super::notes::under;
use super::*;

const EXPORT: &str = "catalogue_book_export";

#[test]
fn an_export_is_a_read_and_every_change_of_books_needs_csrf_evidence() {
    let fixture = fixture(&[]);
    let books = || fixture.application().query_row("SELECT COUNT(*) FROM books", [], |row| row.get::<_, i64>(0)).unwrap();
    let there = books();
    let watcher = fixture.application();
    let version = || watcher.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0)).unwrap();
    let jobs = fixture.jobs();
    let engine = jobs.engine;
    let (code, _, diagnostics) = session_granted(&jobs, &["jobs", "recovery", "correlated", "authentication"], |peer| {
        let (token, csrf) = peer.operator();
        let (write, read) = (evidence(&token, "", &csrf), evidence(&token, "", ""));

        // No change is accepted without the evidence, or with another's.
        for evidence in [read.clone(), evidence(&token, "", &"f".repeat(csrf.len()))] {
            let (denied, held) = peer.authorize(for_submit(1), evidence);
            assert_eq!(denied["outcome"], "denied", "{denied}");
            peer.release(&held, "received");
        }
        let import = json!({ "operation": "import_books", "books": [crate::persistence::transfer::tests::book("Atlas", vec![])] });
        let imported = peer.change(engine, 1, &import, &write);
        assert_eq!((&imported["outcome"], books()), (&json!("committed"), there + 1), "{imported}");
        let book = imported["applied"]["books"][0][0].clone();
        let previews = json!({ "mode": "random", "random_count": 2, "pages": [] });
        for (at, change) in [
            json!({ "operation": "save_book_defaults", "book": book, "navigation": "expanded", "previews": previews }),
            json!({ "operation": "clear_cover", "book": book, "expected": null }),
        ].iter().enumerate() {
            let changed = peer.change(engine, 2 + at as u64, change, &write);
            assert_eq!(changed["outcome"], "committed", "{changed}");
        }

        let before = version();
        let (authorized, held) = peer.authorize(for_read(EXPORT, "books", None), read.clone());
        assert_eq!((&authorized["outcome"], &authorized["write"]), (&json!("authorized"), &json!(false)), "{authorized}");
        let accepted = peer.call(under(json!({ "type": EXPORT, "read": "books", "query": { "books": [book] } }), &held));
        peer.release(&held, "consumed");
        assert_eq!(accepted["state"], "pending", "{accepted}");
        assert!(retained(peer, &accepted) > 0);
        peer.call(json!({ "type": "read_release", "read_id": accepted["read_id"], "owner": accepted["owner"] }));
        assert_eq!(version(), before);

        // An authorization for one kind of read opens no other.
        let (_, held) = peer.authorize(for_read("catalogue_books", "books", None), read.clone());
        let other = peer.call(under(json!({ "type": EXPORT, "read": "books", "query": { "books": [book] } }), &held));
        assert_eq!(error(&other), "authority_mismatch", "{other}");
        peer.release(&held, "received");
        let bare = peer.call(json!({ "type": EXPORT, "read": "books", "query": { "books": [book] } }));
        assert_eq!(error(&bare), "authority_required", "{bare}");
    });
    assert_eq!(code, 0, "{diagnostics}");
}
