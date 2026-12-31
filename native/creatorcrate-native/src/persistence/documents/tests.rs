//! The two decisions about a document, against a real database with the
//! application's own schema.

use super::*;
use crate::persistence::covers::{ASSET_MISSING, ASSET_NOT_FOUND, STALE_SOURCE};
use crate::persistence::books::BOOK_NOT_FOUND;
use crate::persistence::creation::tests::Db;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Of project 9, whose directory is owned, the document 93, the image 90 and
/// the missing document 92; of the archived project 8 the document 80, whose
/// directory is not; and two Books, the first with the managed cover `m`.
fn documents() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(&format!(
            "UPDATE assets SET mime_type = 'image/png' WHERE id = 90;
             UPDATE projects SET project_dir = '000009-x' WHERE id = 9;
             UPDATE projects SET project_dir = '000008-x' WHERE id = 8;
             INSERT OR REPLACE INTO project_directory_ownership (project_id, token, state) VALUES (9, '{TOKEN}', 'bound');
             DELETE FROM project_directory_ownership WHERE project_id = 8;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES
                 (92, 9, 'c.kra', 'c.kra', 'kra', 'application/x-krita', 1, 'then', 0),
                 (93, 9, 'art/d.kra', 'd.kra', 'KRA', 'application/x-krita', 1, 'then', 1),
                 (80, 8, 'e.kra', 'e.kra', 'kra', 'application/x-krita', 1, 'then', 1);
             INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 1), (2, 'Birds', 2);
             INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
                 VALUES ('m', 'book-covers/m.png', 'book-covers', 'image/png', 1, 1, 1, printf('%064d', 0));
             INSERT INTO book_primary_images (book_id, managed_asset_id) VALUES (1, 'm');"
        ))
        .unwrap();
    db
}

fn primary(project: i64, asset: i64) -> Selection {
    Selection::PrimaryImage { project, asset }
}

fn cover(book: i64, asset: i64, expected: Option<Option<Source>>) -> Selection {
    Selection::Cover { book, asset, expected }
}

fn planned(db: &Db, selection: &Selection) -> Decided<Option<Document>> {
    Store::open(&db.path).unwrap().plan_document(selection).unwrap()
}

fn read() -> Document {
    Document { project: 9, path: "art/d.kra".to_owned(), generation: 0, directory: "000009-x".to_owned(), owner: TOKEN.to_owned() }
}

#[test]
fn a_plan_tells_where_a_document_is_or_why_it_cannot_be_selected() {
    let db = documents();
    let managed = || Some(Some(Source::Managed("m".to_owned())));
    for selection in [primary(9, 93), cover(1, 93, None), cover(1, 93, managed()), cover(2, 93, Some(None))] {
        assert_eq!(planned(&db, &selection), Ok(Some(read())), "{selection:?}");
    }
    assert_eq!(planned(&db, &cover(1, 80, None)), Ok(None), "nothing proves the directory of project 8");
    for (selection, code) in [
        (primary(6, 93), "project_not_found"),
        (primary(8, 80), "project_archived"),
        (primary(9, 80), ASSET_NOT_FOUND),
        (primary(9, 92), ASSET_MISSING),
        (primary(9, 90), ASSET_UNSUPPORTED),
        (cover(7, 93, None), BOOK_NOT_FOUND),
        (cover(1, 93, Some(None)), STALE_SOURCE),
        (cover(1, 7, None), ASSET_NOT_FOUND),
        (cover(1, 92, None), ASSET_MISSING),
        (cover(1, 90, None), ASSET_UNSUPPORTED),
    ] {
        assert_eq!(planned(&db, &selection), Err(Refusal::code(code)), "{selection:?}");
    }
}

#[test]
fn a_document_is_selected_only_as_the_one_that_was_read() {
    let mut db = documents();
    let count = |db: &Db| db.number("SELECT (SELECT count(*) FROM project_primary_images) + (SELECT count(*) FROM book_primary_images WHERE asset_id IS NOT NULL)");
    for other in [
        Document { project: 8, ..read() },
        Document { path: "d.kra".to_owned(), ..read() },
        Document { generation: 1, ..read() },
        Document { directory: "000009-y".to_owned(), ..read() },
        Document { owner: "f".repeat(64), ..read() },
    ] {
        for selection in [primary(9, 93), cover(1, 93, None)] {
            assert_eq!(db.write(|w| w.select_document(&selection, &other)), Err(Refusal::code(SOURCE_CHANGED)), "{other:?}");
        }
    }
    assert_eq!(count(&db), 0);
    let selected = |changed| Ok(Selected { changed, project: Some(9) });
    for (selection, first) in [(primary(9, 93), true), (cover(1, 93, None), true), (cover(1, 93, Some(Some(Source::Asset(93)))), false)] {
        assert_eq!(db.write(|w| w.select_document(&selection, &read())), selected(first), "{selection:?}");
        assert_eq!(db.write(|w| w.select_document(&selection, &read())), selected(false), "{selection:?}");
        assert!(Store::open(&db.path).unwrap().selects(&selection).unwrap());
    }
    assert!(!Store::open(&db.path).unwrap().selects(&cover(2, 93, None)).unwrap());
    assert_eq!((count(&db), db.number("SELECT count(*) FROM managed_assets")), (2, 1));
}

/// A selection a scan made becomes the user's own.
#[test]
fn a_selected_document_is_the_users_choice() {
    let mut db = documents();
    db.conn().execute("INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (9, 93, 'automatic')", []).unwrap();
    assert!(!Store::open(&db.path).unwrap().selects(&primary(9, 93)).unwrap());
    assert!(db.write(|w| w.select_document(&primary(9, 93), &read())).unwrap().changed);
    assert_eq!(db.text("SELECT provenance FROM project_primary_images").unwrap(), "manual");
}
