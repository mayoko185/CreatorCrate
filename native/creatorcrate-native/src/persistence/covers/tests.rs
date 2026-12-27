//! The covers of Books, against a real database with the application's own
//! schema.

use serde_json::{Value, json};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// Atlas (1), Birds (2) and Cats (3); a managed image `m`; and assets of the
/// project 9: the image 90, 91 as one without a media type, 92 missing, 93 a
/// Krita document, 94 a Krita archive and 95 an image recorded as another.
fn books() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "UPDATE assets SET mime_type = 'image/png' WHERE id = 90;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES
                 (91, 9, 'b.png', 'b.png', 'png', '', 1, 'then', 1), (92, 9, 'c.png', 'c.png', 'png', 'image/png', 1, 'then', 0),
                 (93, 9, 'd.kra', 'd.kra', 'KRA', 'application/x-krita', 1, 'then', 1), (94, 9, 'e.krz', 'e.krz', 'krz', 'application/x-krita', 1, 'then', 1),
                 (95, 9, 'f.jpg', 'f.jpg', 'jpg', 'image/png', 1, 'then', 1), (96, 9, 'g.JPG', 'g.JPG', 'JPG', 'image/JPEG', 1, 'then', 1);
             INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 2), (2, 'Birds', 1), (3, 'Cats', 0);
             INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
                 VALUES ('m', 'book-covers/m.png', 'book-covers', 'image/png', 1, 1, 1, printf('%064d', 0));",
        )
        .unwrap();
    db
}

fn manage(db: &Db, book: i64) {
    db.conn()
        .execute("INSERT OR REPLACE INTO book_primary_images (book_id, managed_asset_id) VALUES (?1, 'm')", [book])
        .unwrap();
}

fn stored(db: &Db) -> String {
    db.text("SELECT COALESCE(group_concat(book_id || ':' || COALESCE(asset_id, managed_asset_id)), '') FROM book_primary_images").unwrap()
}

fn told(db: &Db, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| read(&store, out))
}

#[test]
fn an_asset_recorded_as_an_image_is_selected() {
    let mut db = books();
    let selected = |changed| Ok(Selected { changed, project: Some(9) });
    assert_eq!(db.write(|w| w.select_cover(1, 90, None)), selected(true));
    assert_eq!(db.write(|w| w.select_cover(1, 90, None)), selected(false));
    assert_eq!(db.write(|w| w.select_cover(1, 96, None)), selected(true));
    assert_eq!(stored(&db), "1:96");
}

#[test]
fn what_cannot_be_a_cover_changes_nothing() {
    let mut db = books();
    for (book, asset, code) in [
        (9, 90, BOOK_NOT_FOUND),
        (1, 1, ASSET_NOT_FOUND),
        (1, 91, ASSET_UNSUPPORTED),
        (1, 92, ASSET_MISSING),
        (1, 93, NEEDS_PROBE),
        (1, 94, ASSET_UNSUPPORTED),
        (1, 95, ASSET_UNSUPPORTED),
    ] {
        assert_eq!(db.write(|w| w.select_cover(book, asset, None)), Err(Refusal::code(code)), "{asset}");
    }
    assert_eq!(stored(&db), "");
}

/// A managed image's selection is replaced and cleared as any other, and the
/// image stays.
#[test]
fn a_selection_is_changed_only_from_the_one_expected() {
    let mut db = books();
    manage(&db, 1);
    let managed = || Source::Managed("m".to_owned());
    for expected in [None, Some(Source::Asset(90)), Some(Source::Managed("n".to_owned()))] {
        assert_eq!(db.write(|w| w.select_cover(1, 90, Some(&expected))).unwrap_err().code, STALE_SOURCE);
        assert_eq!(db.write(|w| w.clear_cover(1, expected.as_ref())).unwrap_err().code, STALE_CLEAR);
    }
    assert_eq!(stored(&db), "1:m");
    assert!(db.write(|w| w.select_cover(1, 90, Some(&Some(managed())))).unwrap().changed);
    assert!(db.write(|w| w.select_cover(2, 90, Some(&None))).unwrap().changed);
    assert_eq!(db.write(|w| w.clear_cover(1, Some(&managed()))).unwrap_err().code, STALE_CLEAR);
    assert_eq!(db.write(|w| w.clear_cover(1, Some(&Source::Asset(90)))), Ok(Selected { changed: true, project: None }));
    assert_eq!(db.write(|w| w.clear_cover(1, None)), Ok(Selected { changed: false, project: None }));
    assert_eq!(db.write(|w| w.clear_cover(9, None)).unwrap_err().code, BOOK_NOT_FOUND);
    manage(&db, 1);
    assert!(db.write(|w| w.clear_cover(1, Some(&managed()))).unwrap().changed);
    assert_eq!((stored(&db).as_str(), db.number("SELECT COUNT(*) FROM managed_assets")), ("2:90", 1));
}

#[test]
fn covers_are_told_of_every_book_that_exists() {
    let db = books();
    manage(&db, 1);
    db.conn().execute("INSERT INTO book_primary_images (book_id, asset_id) VALUES (2, 90)", []).unwrap();
    let covers = told(&db, |store, out| store.browse_covers(out, &[1, 9, 2, 3]));
    assert_eq!(covers.iter().map(|cover| (cover[1].as_i64().unwrap(), &cover[2], &cover[3])).collect::<Vec<_>>(), [
        (1, &Value::Null, &json!("m")),
        (2, &json!(90), &Value::Null),
        (3, &Value::Null, &Value::Null),
    ]);
    assert_eq!(covers[1].as_array().unwrap()[4..10], [json!(9), json!("a.png"), json!("a.png"), json!("png"), json!("image/png"), json!(1)]);
    assert_eq!(covers[0].as_array().unwrap().len(), 14);
}

#[test]
fn the_books_an_asset_covers_are_told_in_the_order_of_the_shelf() {
    let db = books();
    db.conn().execute("INSERT INTO book_primary_images (book_id, asset_id) VALUES (1, 90), (2, 90), (3, 96)", []).unwrap();
    let titles = |asset| told(&db, |store, out| store.browse_covered(out, asset)).iter().map(|book| book[2].clone()).collect::<Vec<_>>();
    assert_eq!(titles(90), [json!("Birds"), json!("Atlas")]);
    assert_eq!(titles(91), [] as [Value; 0]);
}
