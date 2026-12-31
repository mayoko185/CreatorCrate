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

#[test]
fn what_a_locator_names_is_told_with_why_it_cannot_be_a_cover() {
    let db = books();
    let slug = db.text("SELECT slug FROM projects WHERE id = 9").unwrap();
    let link = |slug: &str, path: &str| told(&db, |store, out| store.browse_link(out, slug, path));
    for (path, asset, code) in [
        ("a.png", json!(90), Value::Null),
        ("g.JPG", json!(96), Value::Null),
        ("b.png", json!(91), json!(ASSET_UNSUPPORTED)),
        ("c.png", json!(92), json!(ASSET_MISSING)),
        ("d.kra", json!(93), json!(NEEDS_PROBE)),
        ("none.png", Value::Null, json!(ASSET_NOT_FOUND)),
    ] {
        assert_eq!(link(&slug, path), [json!([tag::LINK, asset, code])], "{path}");
    }
    assert_eq!(link("no such project", "a.png"), [] as [Value; 0]);
}

#[test]
fn a_managed_image_is_told_as_it_is_recorded() {
    let db = books();
    let of = |id: &str| told(&db, |store, out| store.browse_managed(out, id));
    let [image] = &of("m")[..] else { panic!() };
    assert_eq!(image.as_array().unwrap()[..9], json!([tag::MANAGED, "m", "book-covers/m.png", "book-covers", "image/png", 1, 1, 1, "0".repeat(64)]).as_array().unwrap()[..]);
    assert_eq!((image.as_array().unwrap().len(), of("other")), (10, vec![]));
}

/// A refusal is committed as it is, so nothing may be written before it.
#[test]
fn a_book_is_saved_with_its_cover_or_not_at_all() {
    let mut db = books();
    let image = |id: &str| Managed {
        id: id.to_owned(),
        storage_key: format!("book-covers/{id}/source.png"),
        media_type: "image/png",
        size: 1,
        width: 1,
        height: 1,
        sha256: "1".repeat(64),
    };
    let one = |title: &str| Some(Submitted::One(title.to_owned()));
    let state = |db: &Db| (stored(db), db.text("SELECT group_concat(title || updated_at) FROM books").unwrap(), db.number("SELECT COUNT(*) FROM managed_assets"));
    let before = state(&db);
    for (book, title, expected, code) in [
        (9, one(" "), None, BOOK_NOT_FOUND),
        (1, one(" "), Some(Source::Managed("m".to_owned())), BOOK_INVALID),
        (1, one("New"), Some(Source::Managed("m".to_owned())), STALE_SOURCE),
        (1, one("New"), Some(Source::Asset(90)), STALE_SOURCE),
    ] {
        assert_eq!(db.write(|w| w.update_covered_book(book, title.as_ref(), &expected, &image("a"))).unwrap_err().code, code);
        assert_eq!(state(&db), before, "{code}");
    }
    assert_eq!(db.write(|w| w.add_covered_book("", &image("a"))).unwrap_err().code, BOOK_INVALID);
    assert_eq!(state(&db), before);
    let saved = db.write(|w| w.update_covered_book(1, one(" New ").as_ref(), &None, &image("a"))).unwrap();
    assert_eq!((saved.book.title.as_str(), saved.retitled), ("New", true));
    let saved = db.write(|w| w.update_covered_book(1, None, &Some(Source::Managed("a".to_owned())), &image("b"))).unwrap();
    assert_eq!((saved.book.title.as_str(), saved.retitled), ("New", false));
    let added = db.write(|w| w.add_covered_book("Last", &image("c"))).unwrap();
    assert_eq!((stored(&db), added.book.sort_order), (format!("1:b,{}:c", added.book.id), 3));
}
