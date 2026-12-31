//! The decisions about Pages, their revisions, places and orders, their keyed
//! creations and the reads of them, against a real database with the
//! application's own schema.

use serde_json::{Value, json};

use super::*;
use crate::persistence::category::ledger::{Capability, Fingerprint};
use crate::persistence::creation::tests::{Db, OWNER};
use crate::persistence::creation::{Admission, Completion, Entity, Kind, Resolved, Settled};
use crate::persistence::presets::tests::records;
use crate::persistence::tests::GENERATION;

const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DAY_MS: i64 = 86_400_000;

/// Books 1 `Atlas` and 2 `Birds`, whose one Chapter is 13. Atlas holds, in
/// this order, the Page 21, the Chapter 11 with its Pages 23 and 22, the
/// Chapter 12 without any and the Page 24. Page 22 is connected to the
/// project 7 and the asset 90 of project 9.
pub(super) fn pages() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0), (2, 'Birds', 1);
             INSERT INTO chapters (id, book_id, title, sort_order) VALUES (11, 1, 'North', 0), (12, 1, 'South', 1), (13, 2, 'Owls', 0);
             INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order, updated_at) VALUES
                 (21, 1, NULL, 'Preface', '# Hello', 0, 'before'), (22, 1, 11, 'Two', 'two', 1, 'before'),
                 (23, 1, 11, 'One', 'one', 0, 'before'), (24, 1, NULL, 'Index', '', 1, 'before');
             INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES
                 (1, 'page', 21, 0), (1, 'chapter', 11, 1), (1, 'chapter', 12, 2), (1, 'page', 24, 3), (2, 'chapter', 13, 0);
             INSERT INTO note_projects VALUES (22, 7);
             INSERT INTO note_assets VALUES (22, 90);",
        )
        .unwrap();
    db
}

/// Every Page as `id:container/position`, then the contents of the Books.
pub(super) fn places(db: &Db) -> String {
    let pages = "SELECT group_concat(id || ':' || COALESCE('c' || chapter_id, 'b' || book_id) || '/' || sort_order, ' ') FROM (SELECT * FROM notes ORDER BY id)";
    let contents =
        "SELECT group_concat(substr(item_type, 1, 1) || item_id || ':' || sort_order, ' ') FROM (SELECT * FROM book_contents ORDER BY book_id, sort_order)";
    format!("{} | {}", db.text(pages).unwrap_or_default(), db.text(contents).unwrap_or_default())
}

const AS_STARTED: &str = "21:b1/0 22:c11/1 23:c11/0 24:b1/1 | p21:0 c11:1 c12:2 p24:3 c13:0";

fn connections(db: &Db, page: i64) -> String {
    let of = |table: &str, column: &str| {
        db.text(&format!("SELECT COALESCE(group_concat({column}), '-') FROM (SELECT * FROM {table} WHERE note_id = {page} ORDER BY {column})")).unwrap()
    };
    format!("{} {}", of("note_projects", "project_id"), of("note_assets", "asset_id"))
}

fn one(text: &str) -> Option<Submitted> {
    Some(Submitted::One(text.to_owned()))
}

fn unchanged() -> Change {
    Change { title: None, content: None, projects: None, assets: None }
}

pub(super) fn told<T>(decided: Decided<T>) -> (&'static str, Vec<(&'static str, String)>) {
    let refusal = decided.err().expect("a refusal");
    (refusal.code, refusal.fields.into_iter().map(|field| (field.field, field.message)).collect())
}

fn read(db: &Db, body: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    // A text longer than a record is told ahead of it, in parts.
    let mut parts: Vec<String> = Vec::new();
    let mut whole = Vec::new();
    for mut record in records(|out| body(&store, out)) {
        let values = record.as_array_mut().unwrap();
        if let [Value::String(part)] = values.as_slice() {
            parts.push(part.clone());
            continue;
        }
        for value in values {
            if value.is_array() {
                *value = std::mem::take(&mut parts).concat().into();
            }
        }
        whole.push(record);
    }
    whole
}

#[test]
fn a_save_keeps_the_page_it_replaces_and_one_of_nothing_new_writes_nothing() {
    let mut db = pages();
    let same = Change {
        title: one("  Two "),
        content: one("two"),
        projects: Some(Ids::Given(vec![7])),
        assets: Some(Ids::Given(vec![90])),
    };
    for change in [&same, &unchanged()] {
        let (page, changed) = db.write(|w| w.update_page(22, change)).unwrap();
        assert_eq!((page.title.as_str(), changed, page.updated_at.as_str()), ("Two", false, "before"));
    }
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions"), 0);

    let long = "é漢🦄\n".repeat(30_000);
    let change = Change { title: one(" New "), content: one(&long), projects: Some(Ids::Given(vec![9, 7])), assets: Some(Ids::Given(vec![])) };
    let (page, changed) = db.write(|w| w.update_page(22, &change)).unwrap();
    assert!(changed && page.updated_at != "before" && page.title == "New", "{page:?}");
    assert_eq!(connections(&db, 22), "7,9 -");
    assert_eq!(db.text("SELECT content FROM notes WHERE id = 22").unwrap(), long);
    assert_eq!(
        db.text("SELECT json_array(note_id, title, content, project_ids_json, asset_ids_json, source_updated_at) FROM note_revisions").unwrap(),
        r#"[22,"Two","two","[7]","[90]","before"]"#
    );
    // Only a connection.
    let (_, changed) = db.write(|w| w.update_page(22, &Change { projects: Some(Ids::Given(vec![7])), ..unchanged() })).unwrap();
    assert!(changed);
    assert_eq!(db.text("SELECT group_concat(project_ids_json, ' ') FROM note_revisions").unwrap(), "[7] [7,9]");
    assert_eq!(db.text("SELECT content FROM notes WHERE id = 22").unwrap(), long);
    // In its Chapter it stays where it was.
    assert_eq!(places(&db), AS_STARTED);
}

#[test]
fn what_a_save_submits_wrongly_is_told_at_once_and_nothing_is_written() {
    let mut db = pages();
    let wrong = Change { title: one(" "), content: Some(Submitted::Unusable), projects: Some(Ids::Unlisted), assets: Some(Ids::Malformed) };
    let messages = [
        ("title", "Title is required."),
        ("content", "Content must be a string."),
        ("projectIds", "projectIds must be an array."),
        ("assetIds", "assetIds must contain positive integer IDs."),
    ];
    let expected = |messages: &[(&'static str, &str)]| messages.iter().map(|(field, message)| (*field, (*message).to_owned())).collect::<Vec<_>>();
    assert_eq!(told(db.write(|w| w.update_page(22, &wrong))), (NOTE_INVALID, expected(&messages)));
    let missing = Change { projects: Some(Ids::Given(vec![7, 700, 600])), assets: Some(Ids::Given(vec![8])), ..unchanged() };
    assert_eq!(
        told(db.write(|w| w.update_page(22, &missing))),
        (NOTE_INVALID, expected(&[("projectIds", "Project 700 not found."), ("assetIds", "Asset 8 not found.")]))
    );
    let units = Change { title: one(&"🦄".repeat(101)), ..unchanged() };
    assert_eq!(told(db.write(|w| w.update_page(22, &units))), (NOTE_INVALID, expected(&[("title", "Title must be 200 characters or fewer.")])));
    assert!(db.write(|w| w.update_page(22, &Change { title: one(&"🦄".repeat(100)), ..unchanged() })).is_ok());
    assert_eq!(told(db.write(|w| w.update_page(99, &unchanged()))).0, NOTE_NOT_FOUND);
}

#[test]
fn as_many_revisions_are_kept_as_the_setting_says() {
    let mut db = pages();
    let save = |db: &mut Db, text: &str| db.write(|w| w.update_page(22, &Change { content: one(text), ..unchanged() })).unwrap();
    for at in 0..13 {
        save(&mut db, &format!("text {at}"));
    }
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions"), 10);
    let set = |db: &Db, count: &str| {
        db.conn().execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('notes.revision_retention_count', ?1)", [count]).unwrap()
    };
    set(&db, "2");
    // Nothing new prunes nothing.
    save(&mut db, "text 12");
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions"), 10);
    save(&mut db, "last");
    assert_eq!(db.text("SELECT group_concat(content) FROM (SELECT content FROM note_revisions ORDER BY id)").unwrap(), "text 11,text 12");
    set(&db, "9007199254740991");
    save(&mut db, "more");
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions"), 3);
}

/// Revision 500 of the Page 22, which keeps `projects` and `assets`.
fn kept(db: &Db, projects: &str, assets: &str) {
    db.conn()
        .execute(
            "INSERT OR REPLACE INTO note_revisions (id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
             VALUES (500, 22, 'Kept', 'kept', ?1, ?2, 'before')",
            [projects, assets],
        )
        .unwrap();
}

#[test]
fn a_revision_that_keeps_its_ids_in_no_order_is_read_and_restored() {
    let mut db = pages();
    db.conn().execute_batch("INSERT INTO projects (id, title, slug, status, project_type) VALUES (3, 'c', 'c', 'tbd', 'images');").unwrap();
    kept(&db, "[9, 3, 7]", "[90]");
    let readable = |db: &Db| readable_connections(&db.conn(), 500).unwrap();
    assert!(readable(&db));
    assert!(db.write(|w| w.restore_revision(22, 500)).unwrap().1);
    assert_eq!(connections(&db, 22), "3,7,9 90");
    assert_eq!(db.text("SELECT project_ids_json FROM note_revisions WHERE id = 500").unwrap(), "[9, 3, 7]", "what is kept is not rewritten");
    // What the next save keeps of it is in order.
    db.write(|w| w.update_page(22, &Change { content: one("later"), ..unchanged() })).unwrap();
    assert_eq!(db.text("SELECT project_ids_json FROM note_revisions ORDER BY id DESC LIMIT 1").unwrap(), "[3,7,9]");
}

#[test]
fn what_is_no_list_of_distinct_ids_is_malformed_in_any_order() {
    let mut db = pages();
    for whole in ["[]", "[1]", "[5, 2, 9]", "[9007199254740991, 1]"] {
        kept(&db, whole, whole);
        assert!(readable_connections(&db.conn(), 500).unwrap(), "{whole}");
    }
    let malformed = [
        "[9, 7, 9]", "[7, 7]", "[9, 0]", "[9, -7]", "[9007199254740992, 1]", "[1, 9223372036854775807]", "[1, 9223372036854775808]", "[9, 7.0]",
        "[9, 7.5]", "[9, \"7\"]", "[9, null]", "[9, true]", "[9, [7]]", "[9, {}]", "[9,", "", "9", "\"9\"", "null", "{\"0\":9}",
    ];
    for broken in malformed {
        for (projects, assets) in [(broken, "[]"), ("[]", broken)] {
            kept(&db, projects, assets);
            assert!(!readable_connections(&db.conn(), 500).unwrap(), "{projects} {assets}");
            assert_eq!(told(db.write(|w| w.restore_revision(22, 500))).0, REVISION_MALFORMED);
        }
    }
    assert_eq!(connections(&db, 22), "7 90");
}

#[test]
fn a_revision_is_restored_as_one_save_or_not_at_all() {
    let mut db = pages();
    db.write(|w| w.update_page(22, &Change { title: one("Later"), content: one("later"), projects: Some(Ids::Given(vec![9])), assets: Some(Ids::Given(vec![])) }))
        .unwrap();
    let first = db.number("SELECT id FROM note_revisions");
    let (page, changed) = db.write(|w| w.restore_revision(22, first)).unwrap();
    assert_eq!((page.title.as_str(), changed), ("Two", true));
    assert_eq!((connections(&db, 22).as_str(), db.text("SELECT content FROM notes WHERE id = 22").as_deref()), ("7 90", Some("two")));
    assert_eq!(db.text("SELECT group_concat(title) FROM (SELECT * FROM note_revisions ORDER BY id)").unwrap(), "Two,Later");
    // The Page is that revision already.
    assert!(!db.write(|w| w.restore_revision(22, first)).unwrap().1);

    // With one revision kept, the one restored goes with its own save.
    db.conn().execute_batch("INSERT INTO app_meta (key, value) VALUES ('notes.revision_retention_count', '1')").unwrap();
    let later = db.number("SELECT MAX(id) FROM note_revisions");
    assert!(db.write(|w| w.restore_revision(22, later)).unwrap().1);
    assert_eq!((db.text("SELECT content FROM notes WHERE id = 22").as_deref(), db.number("SELECT COUNT(*) FROM note_revisions")), (Some("later"), 1));

    let kept = db.number("SELECT id FROM note_revisions");
    let state = |db: &Db| format!("{} {}", db.text("SELECT title || updated_at FROM notes WHERE id = 22").unwrap(), db.number("SELECT COUNT(*) FROM note_revisions"));
    let before = state(&db);
    assert_eq!(told(db.write(|w| w.restore_revision(21, kept))).0, REVISION_NOT_FOUND);
    assert_eq!(told(db.write(|w| w.restore_revision(99, kept))).0, NOTE_NOT_FOUND);
    db.conn().execute_batch("DELETE FROM assets WHERE id = 90").unwrap();
    assert_eq!(told(db.write(|w| w.restore_revision(22, kept))).0, REVISION_UNAVAILABLE);
    // It can be looked at, with what is gone.
    let told_of = read(&db, |store, out| store.browse_revision(out, 22, kept));
    assert_eq!(told_of.last().unwrap(), &json!([tag::NOTE_ASSET, 90, 0]));
    for malformed in ["title = ' Two'", "title = ''", "project_ids_json = 'no'", "project_ids_json = '{}'", "project_ids_json = '[2,1,2]'", "asset_ids_json = '[1,\"2\"]'", "asset_ids_json = '[0]'"] {
        db.conn().execute_batch(&format!("UPDATE note_revisions SET {malformed}")).unwrap();
        assert_eq!(told(db.write(|w| w.restore_revision(22, kept))).0, REVISION_MALFORMED, "{malformed}");
        db.conn().execute_batch("UPDATE note_revisions SET title = 'Two', project_ids_json = '[7]', asset_ids_json = '[90]'").unwrap();
    }
    assert_eq!(state(&db), before);
}

#[test]
fn a_page_moves_to_the_end_of_where_it_goes_and_leaves_no_gap() {
    let mut db = pages();
    db.conn().execute_batch("INSERT INTO book_page_preview_pages VALUES (1, 21), (1, 23)").unwrap();
    let go = |db: &mut Db, page: i64, to: Container| db.write(|w| w.move_page(page, to)).unwrap();
    let moved = go(&mut db, 21, Container::Chapter(11));
    assert_eq!((moved.from_book, moved.from_chapter, moved.page.chapter_id, moved.page.updated_at.as_str()), (1, None, Some(11), "before"));
    assert_eq!(places(&db), "21:c11/2 22:c11/1 23:c11/0 24:b1/0 | c11:0 c12:1 p24:2 c13:0");
    go(&mut db, 23, Container::Book(1));
    assert_eq!(places(&db), "21:c11/1 22:c11/0 23:b1/1 24:b1/0 | c11:0 c12:1 p24:2 p23:3 c13:0");
    // To another Book, which leaves this Book's preview.
    go(&mut db, 24, Container::Book(2));
    go(&mut db, 23, Container::Chapter(13));
    assert_eq!(places(&db), "21:c11/1 22:c11/0 23:c13/0 24:b2/0 | c11:0 c12:1 c13:0 p24:1");
    assert_eq!(db.text("SELECT group_concat(page_id) FROM book_page_preview_pages").as_deref(), Some("21"));
    let before = places(&db);
    for (page, to) in [(24, Container::Book(2)), (21, Container::Chapter(11))] {
        go(&mut db, page, to);
    }
    assert_eq!(places(&db), before, "where it is, it stays");
    assert_eq!(told(db.write(|w| w.move_page(99, Container::Book(1)))).0, NOTE_NOT_FOUND);
    assert_eq!(told(db.write(|w| w.move_page(21, Container::Book(99)))).0, books::BOOK_NOT_FOUND);
    assert_eq!(told(db.write(|w| w.move_page(21, Container::Chapter(99)))).0, books::CHAPTER_NOT_FOUND);
}

#[test]
fn pages_are_ordered_only_by_an_order_of_all_of_them() {
    let mut db = pages();
    let ordered = db.write(|w| w.reorder_pages(Container::Chapter(11), &[22, 23])).unwrap();
    assert_eq!(ordered, Ordered { count: 2, changed: true });
    assert!(!db.write(|w| w.reorder_pages(Container::Chapter(11), &[22, 23])).unwrap().changed);
    assert!(db.write(|w| w.reorder_pages(Container::Book(1), &[24, 21])).unwrap().changed);
    assert_eq!(places(&db), "21:b1/1 22:c11/0 23:c11/1 24:b1/0 | p21:0 c11:1 c12:2 p24:3 c13:0");
    for wrong in [&[22][..], &[22, 22], &[22, 23, 21], &[22, 21], &[]] {
        let (code, fields) = told(db.write(|w| w.reorder_pages(Container::Chapter(11), wrong)));
        assert_eq!((code, fields[0].1.as_str()), (books::ORDER_INVALID, "Note order must contain every current note exactly once."));
    }
    assert_eq!(told(db.write(|w| w.reorder_pages(Container::Book(1), &[24]))).1[0].1, "Note order must contain every current direct Book Page exactly once.");
    assert_eq!(told(db.write(|w| w.reorder_pages(Container::Chapter(99), &[]))).0, books::CHAPTER_NOT_FOUND);
    assert_eq!(told(db.write(|w| w.reorder_pages(Container::Book(99), &[]))).0, books::BOOK_NOT_FOUND);
}

/// The hierarchy of `pages()`.
fn started() -> Vec<Place> {
    use Place::{Chapter, Inner, Page};
    vec![Page(21), Chapter(11), Inner(23), Inner(22), Chapter(12), Page(24)]
}

#[test]
fn a_whole_hierarchy_is_given_its_order_in_one_step() {
    use Place::{Chapter, Inner, Page};
    let mut db = pages();
    let version = "SELECT total(sort_order) || group_concat(updated_at) FROM notes";
    let before = db.text(version);
    assert!(!db.write(|w| w.reorder_hierarchy(1, &started(), &started())).unwrap());
    assert_eq!((places(&db).as_str(), db.text(version)), (AS_STARTED, before));

    let target = [Chapter(12), Inner(24), Inner(23), Page(22), Chapter(11), Inner(21)];
    assert!(db.write(|w| w.reorder_hierarchy(1, &started(), &target)).unwrap());
    assert_eq!(places(&db), "21:c11/0 22:b1/0 23:c12/1 24:c12/0 | c12:0 p22:1 c11:2 c13:0");
    let told_of: Vec<_> = read(&db, |store, out| store.browse_hierarchy(out, 1)).into_iter().skip(1).map(|record| format!("{}{}", record[1].as_str().unwrap(), record[2])).collect();
    assert_eq!(told_of.join(" "), "chapter12 inner24 inner23 page22 chapter11 inner21");

    // Made from another order than there is now.
    let before = places(&db);
    assert_eq!(told(db.write(|w| w.reorder_hierarchy(1, &started(), &target))).0, HIERARCHY_STALE);
    assert_eq!(told(db.write(|w| w.reorder_hierarchy(1, &target[..5], &target))).0, HIERARCHY_STALE);
    for wrong in [
        &[Chapter(12), Inner(24), Inner(23), Page(22), Chapter(11)][..],
        &[Chapter(12), Inner(24), Inner(23), Page(22), Chapter(11), Inner(21), Inner(21)],
        &[Chapter(12), Inner(24), Inner(23), Page(22), Chapter(11), Inner(22)],
        &[Chapter(12), Inner(24), Inner(23), Page(22), Chapter(13), Inner(21)],
        &[Inner(24), Chapter(12), Inner(23), Page(22), Chapter(11), Inner(21)],
    ] {
        assert_eq!(told(db.write(|w| w.reorder_hierarchy(1, &target, wrong))).0, HIERARCHY_INVALID, "{wrong:?}");
    }
    assert_eq!(told(db.write(|w| w.reorder_hierarchy(9, &[], &[]))).0, books::BOOK_NOT_FOUND);
    assert_eq!(places(&db), before);
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions"), 0);
}

/// A failure anywhere in it leaves everything as it was.
#[test]
fn a_hierarchy_that_cannot_be_written_whole_is_not_written_at_all() {
    use Place::{Chapter, Inner, Page};
    let db = pages();
    db.conn()
        .execute_batch("CREATE TRIGGER broken BEFORE UPDATE OF sort_order ON notes WHEN NEW.id = 22 AND NEW.sort_order = 0 BEGIN SELECT RAISE(ABORT, 'broken'); END;")
        .unwrap();
    let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
    let target = [Chapter(11), Inner(22), Inner(21), Chapter(12), Page(23), Page(24)];
    assert!(!matches!(store.attempt(|w| w.reorder_hierarchy(1, &started(), &target)), super::super::Attempted::Committed(_)));
    assert_eq!(places(&db), AS_STARTED);
}

#[test]
fn a_damaged_hierarchy_is_told_and_never_repaired() {
    for (damaged, why) in [
        ("DELETE FROM book_contents WHERE item_id = 24", "do not name everything"),
        ("UPDATE notes SET chapter_id = 13 WHERE id = 22", "another Book's"),
        ("INSERT INTO book_contents VALUES (1, 'page', 22, 9)", "not directly in it"),
        ("INSERT INTO book_contents VALUES (1, 'chapter', 13, 9)", "not directly in it"),
    ] {
        let mut db = pages();
        db.conn().execute_batch(damaged).unwrap();
        let before = places(&db);
        let (code, fields) = told(db.write(|w| w.reorder_hierarchy(1, &started(), &started())));
        assert_eq!(code, HIERARCHY_DAMAGED, "{damaged}");
        assert!(fields[0].1.contains(why), "{damaged}: {fields:?}");
        let told_of = read(&db, |store, out| store.browse_hierarchy(out, 1));
        assert_eq!((told_of.len(), &told_of[1][0]), (2, &json!(tag::DAMAGE)));
        assert_eq!(places(&db), before);
    }
}

#[test]
fn related_notes_are_each_told_once_in_the_order_of_their_project() {
    let mut db = pages();
    // 24 through an asset of the project alone, 22 both ways, 21 directly.
    db.conn().execute_batch("INSERT INTO note_projects VALUES (21, 9), (22, 9); INSERT INTO note_assets VALUES (24, 90)").unwrap();
    let related = |db: &Db| {
        let mut told_of = Vec::new();
        for record in read(db, |store, out| store.browse_related(out, 9, false)) {
            match record[0].as_u64().unwrap() as u8 {
                tag::NOTE => told_of.push(format!("{}", record[1])),
                tag::LINKED => told_of.last_mut().unwrap().push_str(if record[1] == 1 { "+" } else { "-" }),
                tag::NOTE_ASSET => told_of.last_mut().unwrap().push_str(&format!("a{}", record[1])),
                _ => {}
            }
        }
        told_of.join(" ")
    };
    // The Pages of Chapters come before those outside any.
    assert_eq!(related(&db), "22+a90 21+ 24-a90");
    let ordered = db.write(|w| w.reorder_related(9, &[22, 21, 24], &[24, 22, 21])).unwrap();
    assert_eq!(ordered, Ordered { count: 3, changed: true });
    assert_eq!(related(&db), "24-a90 22+a90 21+");
    assert_eq!(told(db.write(|w| w.reorder_related(9, &[22, 21, 24], &[24, 22, 21]))).0, RELATED_ORDER_STALE);
    for wrong in [&[24, 22][..], &[24, 22, 22], &[24, 22, 23]] {
        assert_eq!(told(db.write(|w| w.reorder_related(9, &[24, 22, 21], wrong))).0, RELATED_ORDER_INVALID);
    }
    assert_eq!(told(db.write(|w| w.reorder_related(99, &[], &[]))).0, PROJECT_NOT_FOUND);
    // One no longer related has no place among them; a new one is last.
    db.conn().execute_batch("DELETE FROM note_assets WHERE note_id = 24; INSERT INTO note_projects VALUES (23, 9)").unwrap();
    assert_eq!(related(&db), "22+a90 21+ 23+");
    db.write(|w| w.reorder_related(9, &[22, 21, 23], &[23, 22, 21])).unwrap();
    assert_eq!(db.text("SELECT group_concat(note_id || ':' || sort_order, ' ') FROM project_related_note_order").as_deref(), Some("23:0 22:1 21:2"));
    assert_eq!(places(&db), AS_STARTED);
}

fn claims(id: &str, kind: Kind) -> Claims {
    Claims::new(kind, id, GENERATION, OWNER, super::super::now_ms() + DAY_MS, Capability::Deliver).unwrap()
}

/// Delivers a keyed creation of a Page twice over: admitted, then completed.
fn deliver(db: &mut Db, claims: &Claims, add: impl Fn(&Write<'_>) -> Result<Decided<Page>, PersistenceError>) -> Completion {
    let fingerprint = Fingerprint::new(1, FP).unwrap();
    if let Admission::Settled(settled) = db.write(|w| w.admit_keyed_creation(claims, &fingerprint)) {
        return Completion::Settled(settled);
    }
    db.write(|w| {
        w.complete_keyed_creation(claims, &fingerprint, |w| {
            let page = match add(w)? {
                Ok(page) => page,
                Err(refusal) => return Ok(Err(refusal)),
            };
            w.record_created_page(page.id, claims)?;
            let id = page.id;
            Ok(Ok((Entity::Page(page), id)))
        })
    })
}

#[test]
fn a_keyed_page_is_created_once_with_everything_of_it() {
    let mut db = pages();
    let id = "1".repeat(32);
    let kind = Kind::of("notes.page.create", "book:1").unwrap();
    assert_eq!((kind, kind.scope().as_ref()), (Kind::BookPage(1), "book:1"));
    db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    let claims = claims(&id, kind);
    let add = |w: &Write<'_>| w.add_page(Container::Book(1), " New ", "text\n", &[9, 7], &[90]);
    let Completion::Committed(Entity::Page(page)) = deliver(&mut db, &claims, add) else { panic!("created") };
    assert_eq!((page.title.as_str(), page.book_id, page.chapter_id, page.sort_order), ("New", 1, None, 2));
    assert_eq!(connections(&db, page.id), "7,9 90");
    assert!(places(&db).ends_with("p21:0 c11:1 c12:2 p24:3 p25:4 c13:0"), "{}", places(&db));
    assert_eq!(db.number("SELECT COUNT(*) FROM note_revisions") + db.number("SELECT COUNT(*) FROM project_related_note_order"), 0);

    let resolved = |db: &mut Db| {
        let Completion::Settled(Settled::Terminal(receipt)) = deliver(db, &claims, add) else { panic!("replayed") };
        receipt.result.unwrap()
    };
    assert!(matches!(resolved(&mut db), Resolved::Available(Entity::Page(found)) if found.id == page.id));
    let created = read(&db, |store, out| store.browse_created_pages(out, &[id.clone(), "2".repeat(32)]));
    assert_eq!(created.iter().map(|record| record[0].as_u64().unwrap() as u8).collect::<Vec<_>>(), [tag::CREATED_BY, tag::NOTE, tag::NOTE_PROJECT, tag::NOTE_PROJECT, tag::NOTE_ASSET]);
    db.write(|w| w.delete_page(page.id)).unwrap();
    assert_eq!(resolved(&mut db), Resolved::Deleted);
    assert_eq!(places(&db), AS_STARTED);
}

#[test]
fn a_refused_page_leaves_a_receipt_and_nothing_else() {
    let mut db = pages();
    let mut at = 0;
    let mut refused = |kind: Kind, add: &dyn Fn(&Write<'_>) -> Result<Decided<Page>, PersistenceError>| {
        at += 1;
        let id = format!("{at:032x}");
        db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
        let Completion::Rejected(refusal) = deliver(&mut db, &claims(&id, kind), add) else { panic!("refused") };
        assert_eq!(places(&db), AS_STARTED);
        told::<()>(Err(refusal))
    };
    let page = Kind::ChapterPage(11);
    assert_eq!(refused(page, &|w| w.add_page(Container::Chapter(11), " ", "", &[], &[])).1, [("title", "Title is required.".to_owned())]);
    assert_eq!(refused(page, &|w| w.add_page(Container::Chapter(99), "a", "", &[], &[])).0, books::CHAPTER_NOT_FOUND);
    assert_eq!(refused(page, &|w| w.add_page(Container::Book(99), "a", "", &[], &[])).0, books::BOOK_NOT_FOUND);
    let (code, fields) = refused(page, &|w| w.add_page(Container::Chapter(11), "a", "", &[88], &[88]));
    assert_eq!((code, fields.len()), (NOTE_INVALID, 2));

    let note = Kind::ProjectNote(7);
    let add = |w: &Write<'_>, host, place, title: &str, assets: &[i64]| w.add_project_page(host, place, title, "", assets);
    assert_eq!(refused(note, &|w| add(w, 99, (Some(1), None), "", &[])).0, PROJECT_NOT_FOUND);
    let (code, fields) = refused(note, &|w| add(w, 7, (Some(1), None), "", &[90]));
    assert_eq!((code, fields), (NOTE_INVALID, vec![("assetIds", "Asset 90 does not belong to this project.".to_owned())]));
    let (code, fields) = refused(note, &|w| add(w, 7, (Some(2), Some(11)), "a", &[]));
    assert_eq!((code, fields), (BOOK_CHAPTER_MISMATCH, vec![("chapterId", "Chapter 11 belongs to Book 1, not Book 2.".to_owned())]));
    assert_eq!(refused(note, &|w| add(w, 7, (None, Some(99)), "a", &[])).0, books::CHAPTER_NOT_FOUND);
}

/// An archived project takes notes as any other.
#[test]
fn a_note_for_a_project_is_connected_to_it_and_its_assets() {
    let mut db = pages();
    db.conn().execute_batch("UPDATE projects SET status = 'archived', archived_at = '2026-01-01' WHERE id = 9").unwrap();
    let page = db.write(|w| w.add_project_page(9, (Some(1), Some(11)), "For nine", "", &[90])).unwrap();
    assert_eq!((page.book_id, page.chapter_id, page.sort_order), (1, Some(11), 2));
    assert_eq!(connections(&db, page.id), "9 90");
}

#[test]
fn pages_are_read_whole_or_without_their_texts() {
    let db = pages();
    let whole = read(&db, |store, out| store.browse_page(out, 22));
    assert_eq!((&whole[0][4], &whole[0][5]), (&json!("Two"), &json!("two")));
    assert_eq!(whole[1..], [json!([tag::NOTE_PROJECT, 7]), json!([tag::NOTE_ASSET, 90])]);
    assert!(read(&db, |store, out| store.browse_page(out, 99)).is_empty());
    let ids = |listed: Listed| -> Vec<i64> {
        read(&db, |store, out| store.browse_pages(out, listed, false)).iter().filter(|record| record[0] == tag::NOTE).map(|record| record[1].as_i64().unwrap()).collect()
    };
    assert_eq!(ids(Listed::All), [23, 22, 21, 24]);
    assert_eq!(ids(Listed::Of(Container::Chapter(11))), [23, 22]);
    assert_eq!(ids(Listed::Of(Container::Book(1))), [21, 24]);
    assert_eq!(ids(Listed::Within(1)), [21, 22, 23, 24]);
    let with = read(&db, |store, out| store.browse_pages(out, Listed::Of(Container::Chapter(11)), true));
    assert_eq!((&with[0], &with[1][5]), (&json!([tag::FOUND, 11]), &json!("one")));
    // Nothing at all of what does not exist.
    assert!(read(&db, |store, out| store.browse_pages(out, Listed::Of(Container::Chapter(99)), true)).is_empty());
}

/// The list of revisions reads none of what they keep.
#[test]
fn revisions_are_listed_without_their_texts() {
    let db = pages();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40)
             INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
             SELECT 22, 'Old', printf('%.*c', 1048576, 'x'), '[7,900]', '[]', 'then' FROM n;",
        )
        .unwrap();
    // Their texts together are more than any read may hold.
    let listed = read(&db, |store, out| store.browse_revisions(out, 22));
    assert_eq!((listed.len(), &listed[1][1], listed[1].as_array().unwrap().len()), (41, &json!(40), 3));
    let one = read(&db, |store, out| store.browse_revision(out, 22, 7));
    assert_eq!((one[1][4].as_str().unwrap().len(), &one[1][7]), (1_048_576, &json!(1)));
    assert_eq!(one[2..], [json!([tag::NOTE_PROJECT, 7, 1]), json!([tag::NOTE_PROJECT, 900, 0])]);
    // Another Page's: this Page exists, the revision does not.
    assert_eq!(read(&db, |store, out| store.browse_revision(out, 21, 7)), [json!([tag::FOUND, 21])]);
    assert!(read(&db, |store, out| store.browse_revision(out, 99, 7)).is_empty());
}
