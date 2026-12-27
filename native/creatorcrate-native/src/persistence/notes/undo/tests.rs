//! Page deletions, their snapshots and their Undo, against a real database
//! with the application's own schema.

use serde_json::{Value, json};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::notes::tests::{pages, places, told};
use crate::persistence::presets::tests::records;

const OWNER_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const OTHER: &str = "3333333333333333333333333333333333333333333333333333333333333333";
/// What the outgoing service wrote when it deleted the Pages 21 and 23 of
/// `fixture.sql`, one after the other (`JSON.stringify`).
const OUTGOING: [(i64, &str); 2] = [
    (21, r##"{"graph":{"note":{"id":21,"book_id":7,"chapter_id":null,"title":"A \"quoted\" \\ title","content":"# é 漢 🦄\n\r\t\b\f\u0001\u001f~~/","sort_order":1,"created_at":"2026-01-02 00:00:01","updated_at":"2026-01-03 00:00:00"},"revisions":[{"id":31,"note_id":21,"title":"Old","content":"was","project_ids_json":"[5]","asset_ids_json":"[]","source_updated_at":"2026-01-02 00:00:01","created_at":"2026-01-02 12:00:00"},{"id":33,"note_id":21,"title":"Older","content":"broken","project_ids_json":"not json","asset_ids_json":"[]","source_updated_at":"2026-01-02 00:00:01","created_at":"2026-01-02 13:00:00"}],"projectIds":[5,6],"assetIds":[],"creationOperationId":"00000000000000000000000000000abc"},"parent":{"bookCreatedAt":"2026-01-01 00:00:01","chapterCreatedAt":null},"before":{"pageOrder":[{"id":20,"sort_order":0},{"id":21,"sort_order":1},{"id":22,"sort_order":2}],"bookContents":[{"book_id":7,"item_type":"page","item_id":20,"sort_order":0},{"book_id":7,"item_type":"chapter","item_id":8,"sort_order":1},{"book_id":7,"item_type":"page","item_id":21,"sort_order":2},{"book_id":7,"item_type":"page","item_id":22,"sort_order":3}],"pageSelected":true},"after":{"pageOrder":[{"id":20,"sort_order":0},{"id":22,"sort_order":1}],"bookContents":[{"book_id":7,"item_type":"page","item_id":20,"sort_order":0},{"book_id":7,"item_type":"chapter","item_id":8,"sort_order":1},{"book_id":7,"item_type":"page","item_id":22,"sort_order":2}],"preview":{"mode":"selected","selectedPageIds":[24]}}}"##),
    (23, r##"{"graph":{"note":{"id":23,"book_id":7,"chapter_id":8,"title":"Inner","content":"x","sort_order":0,"created_at":"2026-01-02 00:00:03","updated_at":"2026-01-02 00:00:03"},"revisions":[],"projectIds":[],"assetIds":[]},"parent":{"bookCreatedAt":"2026-01-01 00:00:01","chapterCreatedAt":"2026-01-01 00:00:02"},"before":{"pageOrder":[{"id":23,"sort_order":0},{"id":24,"sort_order":1}],"bookContents":null,"pageSelected":false},"after":{"pageOrder":[{"id":24,"sort_order":0}],"bookContents":null,"preview":{"mode":"selected","selectedPageIds":[24]}}}"##),
];

/// `OUTGOING` as it was written: two characters a source file does not show.
fn outgoing() -> [(i64, String); 2] {
    OUTGOING.map(|(page, text)| (page, text.replacen("~~", "\u{7f}\u{2028}", 1)))
}

fn named(digit: char) -> Named {
    Named { deletion: digit.to_string().repeat(64), owner_key: OWNER_KEY.to_owned() }
}

fn delete(db: &mut Db, page: i64, digit: char) -> Decided<Deleted> {
    let measured = db.write(|w| w.deletion_bytes(page));
    match db.write(|w| w.delete_page_with_undo(page, &named(digit), measured)) {
        Attempt::Decided(decided) => decided,
        Attempt::Outgrown => panic!("nothing changed since it was measured"),
    }
}

fn undoing(db: &Db, digit: char) -> Undoing {
    let of = |column: &str| db.number(&format!("SELECT {column} FROM note_deletion_snapshots WHERE id = '{}'", named(digit).deletion));
    Undoing { named: named(digit), page: of("note_id"), expires_at: of("expires_at") }
}

fn undo(db: &mut Db, undoing: &Undoing) -> Decided<Restored> {
    let measured = db.write(|w| w.restoration_bytes(undoing));
    match db.write(|w| w.restore_page(undoing, measured)) {
        Attempt::Decided(decided) => decided,
        Attempt::Outgrown => panic!("nothing changed since it was measured"),
    }
}

fn undo_of(db: &mut Db, digit: char) -> Decided<Restored> {
    let undoing = undoing(db, digit);
    undo(db, &undoing)
}

/// Everything a deletion takes or changes, but its receipts.
fn everything(db: &Db) -> Vec<Option<String>> {
    let rows = |table: &str, columns: &str| db.text(&format!("SELECT json_group_array(json_array({columns})) FROM (SELECT * FROM {table} ORDER BY 1, 2, 3)"));
    vec![
        rows("notes", "id, book_id, chapter_id, title, content, sort_order, created_at, updated_at"),
        rows("note_revisions", "id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at, created_at"),
        db.text("SELECT json_group_array(note_id || ' ' || project_id) FROM (SELECT * FROM note_projects ORDER BY 1, 2)"),
        db.text("SELECT json_group_array(note_id || ' ' || asset_id) FROM (SELECT * FROM note_assets ORDER BY 1, 2)"),
        db.text("SELECT json_group_array(note_id || ' ' || operation_id) FROM note_creation_operations"),
        db.text("SELECT json_group_array(book_id || ' ' || page_id) FROM (SELECT * FROM book_page_preview_pages ORDER BY 1, 2)"),
        Some(places(db)),
    ]
}

fn sequences(db: &Db) -> Option<String> {
    db.text("SELECT group_concat(name || seq) FROM (SELECT * FROM sqlite_sequence WHERE name IN ('notes', 'note_revisions') ORDER BY name)")
}

fn read(db: &Db, body: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| body(&store, out))
}

/// The snapshot is byte for byte the outgoing service's, and one that wrote
/// is restored as one of its own.
#[test]
fn a_snapshot_is_the_one_the_application_always_wrote() {
    let mut db = Db::new();
    db.conn().execute_batch(include_str!("fixture.sql")).unwrap();
    let mut states = vec![everything(&db)];
    for ((page, text), digit) in outgoing().iter().zip(['a', 'b']) {
        assert!(delete(&mut db, *page, digit).is_ok());
        let stored = db.text(&format!("SELECT snapshot_json FROM note_deletion_snapshots WHERE id = '{}'", named(digit).deletion)).unwrap();
        assert_eq!(&stored, text);
        states.push(everything(&db));
    }
    // The last first: each needs what the later ones changed as it was.
    for digit in ['b', 'a'] {
        states.pop();
        let undoing = undoing(&db, digit);
        let restored = undo(&mut db, &undoing).unwrap();
        assert_eq!(restored.page, undoing.page);
        assert_eq!(&everything(&db), states.last().unwrap());
    }
}

#[test]
fn an_undone_deletion_leaves_everything_as_it_was() {
    let mut db = pages();
    db.conn()
        .execute_batch(
            "INSERT INTO book_page_preview_pages VALUES (1, 21), (1, 22);
             INSERT INTO note_revisions (id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at) VALUES (5, 22, 'a', 'b', '[]', '[]', 'x'), (9, 22, 'c', 'd', '[]', '[]', 'y');
             INSERT INTO project_related_note_order VALUES (7, 22, 0);",
        )
        .unwrap();
    let before = everything(&db);
    for page in [21, 22, 24] {
        let high = sequences(&db);
        let deleted = delete(&mut db, page, 'a').unwrap();
        let (created_at, expires_at) = deleted.recoverable.unwrap();
        assert_eq!((deleted.page.id, expires_at - created_at), (page, WINDOW_MS));
        assert_ne!(everything(&db), before);
        let restored = undo_of(&mut db, 'a').unwrap();
        assert_eq!((restored.page, restored.book), (page, 1));
        assert_eq!(everything(&db), before, "{page}");
        // The next Page and revision still get ids never given before.
        assert_eq!(sequences(&db), high);
        assert_eq!(db.number("SELECT restored_at IS NOT NULL AND snapshot_json IS NULL FROM note_deletion_snapshots"), 1);
        assert_eq!(told(undo_of(&mut db, 'a')).0, ALREADY_RESTORED);
        db.conn().execute_batch("DELETE FROM note_deletion_snapshots").unwrap();
    }
    // A place among a project's related notes goes with the Page.
    assert_eq!(db.number("SELECT COUNT(*) FROM project_related_note_order"), 0);
    let conn = db.conn();
    conn.execute_batch("DELETE FROM notes WHERE id = 24; INSERT INTO notes (book_id, title) VALUES (2, 'new')").unwrap();
    assert_eq!(db.number("SELECT MAX(id) FROM notes"), 25);
}

#[test]
fn a_deletion_is_undone_only_while_everything_it_names_is_as_it_left_it() {
    let refused = |page: i64, meanwhile: &str| {
        let mut db = pages();
        db.conn()
            .execute_batch(
                "INSERT INTO book_page_preview_pages VALUES (1, 22);
                 INSERT INTO note_creation_operations VALUES (22, '00000000000000000000000000000001');
                 INSERT INTO note_revisions (id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at) VALUES (5, 22, 'a', 'b', '[]', '[]', 'x');",
            )
            .unwrap();
        delete(&mut db, page, 'a').unwrap();
        db.conn().execute_batch(meanwhile).unwrap();
        let before = everything(&db);
        let decided = undo_of(&mut db, 'a');
        let code = decided.err().map(|refusal| refusal.code);
        if code.is_some() {
            assert_eq!(everything(&db), before, "{meanwhile}");
            // The opportunity is still there.
            assert_eq!(db.number("SELECT snapshot_json IS NOT NULL AND restored_at IS NULL FROM note_deletion_snapshots"), 1);
        }
        code
    };
    let note = "INSERT INTO notes (id, book_id, title) VALUES";
    for (page, meanwhile, code) in [
        (22, "UPDATE books SET created_at = 'another' WHERE id = 1", PARENT_MISSING),
        (22, "UPDATE chapters SET created_at = 'another' WHERE id = 11", PARENT_CHANGED),
        (22, "UPDATE chapters SET book_id = 2 WHERE id = 11", PARENT_CHANGED),
        (22, "INSERT INTO notes (id, book_id, title) VALUES (22, 2, 'x')", ID_CONFLICT),
        (22, "INSERT INTO note_revisions (id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at) VALUES (5, 21, 'a', 'b', '[]', '[]', 'x')", ID_CONFLICT),
        (22, "INSERT INTO note_creation_operations VALUES (21, '00000000000000000000000000000001')", ID_CONFLICT),
        (22, "DELETE FROM projects WHERE id = 7", ASSOCIATION_MISSING),
        (22, "DELETE FROM assets WHERE id = 90", ASSOCIATION_MISSING),
        (22, "INSERT INTO notes (id, book_id, chapter_id, title, sort_order) VALUES (30, 1, 11, 'x', 1)", ORDER_CHANGED),
        (22, "INSERT INTO book_page_preview_pages VALUES (1, 21)", PREVIEW_CHANGED),
        (22, "INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (1, 'random', 3)", PREVIEW_CHANGED),
        (21, "UPDATE book_contents SET sort_order = 9 WHERE item_id = 24", ORDER_CHANGED),
        (22, "UPDATE note_deletion_snapshots SET snapshot_version = 2", UNAVAILABLE),
        (22, "UPDATE note_deletion_snapshots SET created_at = 0, expires_at = 1", EXPIRED),
        (22, "UPDATE note_deletion_snapshots SET snapshot_json = NULL", EXPIRED),
    ] {
        if code == EXPIRED {
            let mut db = pages();
            delete(&mut db, page, 'a').unwrap();
            db.conn().execute_batch(meanwhile).unwrap();
            assert_eq!(told(undo_of(&mut db, 'a')).0, EXPIRED);
            continue;
        }
        assert_eq!(refused(page, meanwhile), Some(code), "{meanwhile}");
    }
    // What does not stand in its way: another container's order, and the
    // preview while the Page was not selected.
    assert_eq!(refused(22, &format!("{note} (30, 2, 'x')")), None);
    assert_eq!(refused(23, "DELETE FROM book_page_preview_pages; INSERT INTO book_page_preview_pages VALUES (1, 21)"), None);
}

#[test]
fn a_deletion_is_its_owners_and_only_with_its_own_identity() {
    let mut db = pages();
    delete(&mut db, 22, 'a').unwrap();
    assert_eq!(told(delete(&mut db, 21, 'a')).0, DELETION_ID_CONFLICT);
    assert_eq!(told(delete(&mut db, 22, 'b')).0, NOTE_NOT_FOUND);
    let own = undoing(&db, 'a');
    let expires_at = own.expires_at;
    for other in [
        Undoing { named: Named { owner_key: OTHER.to_owned(), ..named('a') }, page: 22, expires_at },
        Undoing { named: named('c'), page: 22, expires_at },
        Undoing { named: named('a'), page: 21, expires_at },
        Undoing { named: named('a'), page: 22, expires_at: expires_at + 1 },
    ] {
        assert_eq!(told(undo(&mut db, &other)).0, UNAVAILABLE);
    }
    assert!(undo(&mut db, &own).is_ok());
}

/// A failure at its last step takes everything back, the use of the
/// opportunity included.
#[test]
fn an_undo_that_fails_changes_nothing() {
    let mut db = pages();
    delete(&mut db, 22, 'a').unwrap();
    let before = everything(&db);
    db.conn()
        .execute_batch("CREATE TRIGGER broken BEFORE UPDATE OF restored_at ON note_deletion_snapshots BEGIN SELECT RAISE(ABORT, 'broken'); END;")
        .unwrap();
    let undoing = undoing(&db, 'a');
    let mut store = Store::open(&db.path).unwrap();
    assert!(store.write(|w| w.restore_page(&undoing, u64::MAX)).is_err());
    assert_eq!(everything(&db), before);
    db.conn().execute_batch("DROP TRIGGER broken").unwrap();
    assert!(undo(&mut db, &undoing).is_ok());
}

#[test]
fn receipts_are_read_by_their_owner_without_what_they_keep() {
    let mut db = pages();
    db.conn().execute_batch(r#"UPDATE notes SET title = 'A "b" \ é' WHERE id = 23"#).unwrap();
    for (page, digit) in [(22, 'a'), (23, 'b'), (21, 'c')] {
        delete(&mut db, page, digit).unwrap();
    }
    db.conn().execute_batch(&format!("UPDATE note_deletion_snapshots SET created_at = created_at - 5 WHERE id = '{}'", named('a').deletion)).unwrap();
    let list = |db: &Db, owner: &str, parent| -> Vec<(i64, Value)> {
        read(db, |store, out| store.browse_deletions(out, owner, parent)).iter().map(|record| (record[2].as_i64().unwrap(), record[10].clone())).collect()
    };
    assert_eq!(list(&db, OWNER_KEY, Container::Chapter(11)), [(23, json!("A \"b\" \\ é")), (22, json!("Two"))]);
    assert_eq!(list(&db, OWNER_KEY, Container::Book(1)), [(21, json!("Preface"))]);
    assert!(list(&db, OTHER, Container::Book(1)).is_empty());
    let one = |db: &Db, digit: char| {
        let told_of = read(db, |store, out| store.browse_deletion(out, &named(digit)));
        told_of.first().map(|record| (record[8].as_str().unwrap().to_owned(), record[9].clone()))
    };
    assert_eq!(one(&db, 'a'), Some(("available".to_owned(), Value::Null)));
    db.conn().execute_batch(&format!("UPDATE note_deletion_snapshots SET created_at = 0, expires_at = 1 WHERE id = '{}'", named('b').deletion)).unwrap();
    assert_eq!(one(&db, 'b'), Some(("expired".to_owned(), json!(EXPIRED))));
    let restoring = undoing(&db, 'c');
    undo(&mut db, &restoring).unwrap();
    assert_eq!(one(&db, 'c'), Some(("restored".to_owned(), json!(ALREADY_RESTORED))));
    assert_eq!(one(&db, 'd'), None);
    assert_eq!(list(&db, OWNER_KEY, Container::Chapter(11)).len(), 1);

    // A read that finds something expired leaves it to the next change.
    let kept = "SELECT snapshot_json IS NOT NULL FROM note_deletion_snapshots WHERE note_id = 23";
    assert_eq!(db.number(kept), 1);
    db.conn().execute_batch("UPDATE note_deletion_snapshots SET created_at = 1, expires_at = 2 WHERE restored_at IS NOT NULL").unwrap();
    db.write(|w| {
        w.clear_expired_deletions();
        Ok(())
    });
    // Both expired long before their receipts would go.
    assert_eq!(db.number("SELECT COUNT(*) FROM note_deletion_snapshots"), 1);
    assert_eq!(one(&db, 'a').unwrap().0, "available");
    let just = now_ms() - 1;
    db.conn().execute_batch(&format!("UPDATE note_deletion_snapshots SET expires_at = {just}, created_at = 0")).unwrap();
    db.write(|w| {
        w.clear_expired_deletions();
        Ok(())
    });
    assert_eq!(db.text("SELECT count(*) || ' ' || count(snapshot_json) FROM note_deletion_snapshots").as_deref(), Some("1 0"));
}

#[test]
fn a_listing_tells_one_more_than_it_shows() {
    let mut db = pages();
    db.conn()
        .execute_batch("WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 112) INSERT INTO notes (id, book_id, chapter_id, title, sort_order) SELECT i, 1, 12, 'n', i FROM n")
        .unwrap();
    for (at, digit) in "0123456789abc".chars().enumerate() {
        delete(&mut db, 100 + at as i64, digit).unwrap();
    }
    let listed = read(&db, |store, out| store.browse_deletions(out, OWNER_KEY, Container::Chapter(12)));
    assert_eq!(listed.len() as i64, LIST_LIMIT + 1);
    assert_eq!(listed[0][2], 112, "the newest first");
}

/// What a deletion or a restoration does not fit is told before it writes.
#[test]
fn what_outgrew_its_measure_is_left_as_it_is() {
    let mut db = pages();
    let measured = db.write(|w| w.deletion_bytes(22));
    db.conn().execute_batch("UPDATE notes SET content = printf('%.*c', 5000, 'x') WHERE id = 22").unwrap();
    let before = everything(&db);
    for measured in [measured, 0] {
        assert!(matches!(db.write(|w| w.delete_page_with_undo(22, &named('a'), measured)), Attempt::Outgrown));
    }
    assert_eq!((everything(&db), db.number("SELECT COUNT(*) FROM note_deletion_snapshots")), (before, 0));
    delete(&mut db, 22, 'a').unwrap();
    let undoing = undoing(&db, 'a');
    assert!(matches!(db.write(|w| w.restore_page(&undoing, 5000)), Attempt::Outgrown));
}

/// A snapshot larger than any read or specification may be is stored and
/// restored within what a job reserves for it, SQLite's own memory included.
/// The figures of SQLite are the process's, so they are asserted only when
/// this test runs alone.
#[test]
fn a_large_snapshot_stays_within_its_reservation() {
    let mut db = pages();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 36)
             INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
             SELECT 22, 'Old', replace(printf('%.*c', 1048576, 'x'), 'xxxx', 'é' || char(10) || '\"'), '[]', '[]', 'then' FROM n;",
        )
        .unwrap();
    let before = db.text("SELECT group_concat(length(content) || substr(content, 1, 9)) FROM note_revisions");
    let measured = db.write(|w| w.deletion_bytes(22));
    assert!(measured > 40 << 20, "{measured}");
    let sqlite = |reset: i32| {
        // SAFETY: SQLite's process-wide memory statistics, safe at any time.
        unsafe { (ffi::sqlite3_memory_used(), ffi::sqlite3_memory_highwater(reset)) }
    };
    let alone = std::env::args().any(|argument| argument.contains("a_large_snapshot_stays"));
    let within = |what: &str, db: &mut Db, act: &mut dyn FnMut(&Write<'_>) -> Result<bool, PersistenceError>| {
        let (used, _) = sqlite(1);
        let (decided, peak) = crate::allocations::measure_charged(|| db.write(|w| act(w)));
        assert!(decided, "{what}");
        let high = (sqlite(0).1 - used).unsigned_abs();
        println!("{what}: {peak} here and {high} in SQLite of {} bytes for {measured}", working_bytes(measured));
        assert!(peak <= measured + (measured >> 4), "{what}: {peak}");
        // The text here is gone once SQLite has it bound.
        assert!(!alone || high.max(peak + measured) <= working_bytes(measured), "{what}: {peak} and {high} of {}", working_bytes(measured));
    };
    within("measuring", &mut db, &mut |w| Ok(w.deletion_bytes(22)? == measured));
    within("deleting", &mut db, &mut |w| Ok(matches!(w.delete_page_with_undo(22, &named('a'), measured)?, Attempt::Decided(Ok(_)))));
    let undoing = undoing(&db, 'a');
    within("restoring", &mut db, &mut |w| Ok(matches!(w.restore_page(&undoing, measured)?, Attempt::Decided(Ok(_)))));
    assert_eq!(db.text("SELECT group_concat(length(content) || substr(content, 1, 9)) FROM note_revisions"), before);
}
