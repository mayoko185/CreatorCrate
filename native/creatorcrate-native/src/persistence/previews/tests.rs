//! What a Book previews, against a real database with the application's own
//! schema.

use serde_json::{Value, json};

use super::*;
use crate::persistence::defaults::Submitted;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// Atlas (1) with the Pages 21 and 22, and Birds (2) with the Page 31.
fn books() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0), (2, 'Birds', 1);
             INSERT INTO notes (id, book_id, title, content, sort_order) VALUES (21, 1, 'a', '', 0), (22, 1, 'b', '', 1), (31, 2, 'c', '', 0);
             INSERT INTO book_contents VALUES (1, 'page', 21, 0), (1, 'page', 22, 1), (2, 'page', 31, 0);",
        )
        .unwrap();
    db
}

fn chosen(pages: &[i64]) -> Previews {
    Previews { mode: Some("selected"), random_count: Some(7), pages: Some(pages.to_vec()) }
}

fn navigation(value: &str) -> Values {
    vec![Some(Submitted::One(value.to_owned()))]
}

fn told(db: &Db, book: i64) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| store.browse_previews(out, book))
}

fn stored(db: &Db) -> String {
    db.text(
        "SELECT (SELECT group_concat(book_id || mode || random_count) FROM book_page_preview_settings) || ' '
             || COALESCE((SELECT group_concat(book_id || ':' || page_id) FROM book_page_preview_pages), '')",
    )
    .unwrap_or_default()
}

fn saved_navigation(db: &Db) -> Option<String> {
    db.text("SELECT value FROM app_meta WHERE key = 'page_defaults.book_detail.navigation'")
}

#[test]
fn a_book_without_settings_is_told_the_defaults_and_given_none() {
    let db = books();
    // A choice without settings, as nothing here writes it, chooses nothing.
    db.conn().execute("INSERT INTO book_page_preview_pages VALUES (1, 21)", []).unwrap();
    assert_eq!(told(&db, 1), [json!([77, "random", 5])]);
    assert_eq!(db.number("SELECT COUNT(*) FROM book_page_preview_settings"), 0);
    assert_eq!(told(&db, 9), [] as [Value; 0]);
}

#[test]
fn settings_are_replaced_whole() {
    let mut db = books();
    assert_eq!(db.write(|w| w.replace_previews(1, &chosen(&[21, 22]))), Ok(()));
    assert_eq!(told(&db, 1), [json!([77, "selected", 7]), json!([78, 21]), json!([78, 22])]);
    let random = Previews { mode: Some("random"), random_count: Some(25), pages: Some(vec![22]) };
    assert_eq!(db.write(|w| w.replace_previews(1, &random)), Ok(()));
    assert_eq!(stored(&db), "1random25 1:22");
    // What a Page's move to another Book leaves is the trigger's.
    db.conn().execute("UPDATE notes SET book_id = 2, sort_order = 1 WHERE id = 22", []).unwrap();
    assert_eq!(told(&db, 1), [json!([77, "random", 25])]);
    db.conn().execute("DELETE FROM notes WHERE id IN (21, 22)", []).unwrap();
    assert_eq!(stored(&db), "1random25 ");
}

#[test]
fn a_page_of_another_book_or_none_changes_nothing() {
    let mut db = books();
    db.write(|w| w.replace_previews(1, &chosen(&[21]))).unwrap();
    for pages in [[21, 31], [22, 99]] {
        let refusal = db.write(|w| w.replace_previews(1, &chosen(&pages))).unwrap_err();
        assert_eq!((refusal.code, refusal.fields[0].field), (PAGE_NOT_IN_BOOK, "selectedPageIds"));
        assert_eq!(stored(&db), "1selected7 1:21");
    }
    let nothing = Previews { mode: None, random_count: None, pages: None };
    let refusal = db.write(|w| w.replace_previews(1, &nothing)).unwrap_err();
    let fields: Vec<_> = refusal.fields.iter().map(|field| field.field).collect();
    assert_eq!((refusal.code, fields), (INVALID, vec!["mode", "randomCount", "selectedPageIds"]));
    assert_eq!(db.write(|w| w.replace_previews(9, &nothing)).unwrap_err().code, BOOK_NOT_FOUND);
    assert_eq!((mode("Random"), mode("selected")), (None, Some("selected")));
    assert_eq!([0, 1, 25, 26].map(count), [None, Some(1), Some(25), None]);
}

#[test]
fn a_books_defaults_are_saved_with_the_navigation_or_neither_is() {
    let mut db = books();
    db.conn().execute("DELETE FROM app_meta WHERE key = 'page_defaults.book_detail.navigation'", []).unwrap();
    assert_eq!(db.write(|w| w.save_book_defaults(1, &navigation("expanded"), &chosen(&[22]))), Ok(()));
    assert_eq!((saved_navigation(&db).as_deref(), stored(&db).as_str()), (Some("expanded"), "1selected7 1:22"));

    let mut refused = |book: i64, value: &Values, previews: &Previews| {
        let refusal = db.write(|w| w.save_book_defaults(book, value, previews)).unwrap_err();
        assert_eq!((saved_navigation(&db).as_deref(), stored(&db).as_str()), (Some("expanded"), "1selected7 1:22"));
        (refusal.code, refusal.fields.first().map(|field| field.field))
    };
    assert_eq!(refused(1, &navigation("collapsed"), &chosen(&[31])), (PAGE_NOT_IN_BOOK, Some("selectedPageIds")));
    assert_eq!(refused(9, &navigation("collapsed"), &chosen(&[])), (BOOK_NOT_FOUND, None));
    // The navigation is looked at first.
    for value in [navigation("sideways"), vec![None]] {
        assert_eq!(refused(1, &value, &chosen(&[31])).0, crate::persistence::defaults::INVALID);
    }
}

/// A failure of the last write takes the first back with it.
#[test]
fn a_failed_save_leaves_both_as_they_were() {
    let mut db = books();
    db.write(|w| w.save_book_defaults(1, &navigation("expanded"), &chosen(&[21]))).unwrap();
    db.conn()
        .execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON book_page_preview_pages WHEN NEW.page_id = 22 BEGIN SELECT RAISE(ABORT, 'no'); END")
        .unwrap();
    let mut store = Store::open(&db.path).unwrap();
    assert!(store.write(|w| w.save_book_defaults(1, &navigation("collapsed"), &chosen(&[21, 22]))).is_err());
    assert_eq!((saved_navigation(&db).as_deref(), stored(&db).as_str()), (Some("expanded"), "1selected7 1:21"));
}
