//! The primary images of projects, and the reads that name assets and a
//! project's categories, against a real database with the application's own
//! schema.

use serde_json::{Value, json};

use super::super::covers::{ASSET_MISSING, ASSET_UNSUPPORTED, NEEDS_PROBE};
use super::super::tagging::{PROJECT_ARCHIVED, PROJECT_NOT_FOUND};
use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// Of project 9 the images 90 and 91, 92 missing, 93 a Krita document and 94
/// an image recorded as another; 80 of the archived project 8 and 70 of
/// project 7.
fn assets() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "UPDATE assets SET mime_type = 'image/png' WHERE id = 90;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES
                 (91, 9, 'z/B.JPG', 'B.JPG', 'JPG', 'image/JPEG', 1, 'then', 1), (92, 9, 'c.png', 'c.png', 'png', 'image/png', 1, 'then', 0),
                 (93, 9, 'd.kra', 'd.kra', 'KRA', 'application/x-krita', 1, 'then', 1), (94, 9, 'e.jpg', 'e.jpg', 'jpg', 'image/png', 1, 'then', 1),
                 (80, 8, 'a.png', 'a.png', 'png', 'image/png', 1, 'then', 1), (70, 7, 'a.png', 'a.png', 'png', 'image/png', 1, 'then', 1);",
        )
        .unwrap();
    db
}

fn choose(db: &Db, project: i64, asset: i64, provenance: &str) {
    db.conn()
        .execute("INSERT OR REPLACE INTO project_primary_images (project_id, asset_id, provenance) VALUES (?1, ?2, ?3)", params![project, asset, provenance])
        .unwrap();
}

fn stored(db: &Db) -> String {
    db.text("SELECT COALESCE(group_concat(project_id || ':' || asset_id || ':' || provenance), '') FROM project_primary_images").unwrap()
}

fn told(db: &Db, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| read(&store, out))
}

#[test]
fn an_asset_recorded_as_an_image_becomes_its_projects_own_choice() {
    let mut db = assets();
    let selected = |changed| Ok(Selected { changed, project: Some(9) });
    choose(&db, 9, 90, "automatic");
    assert_eq!(db.write(|w| w.select_primary_image(9, 90)), selected(true), "a scan's selection becomes the user's");
    assert_eq!(db.write(|w| w.select_primary_image(9, 90)), selected(false));
    assert_eq!(db.write(|w| w.select_primary_image(9, 91)), selected(true));
    assert_eq!(stored(&db), "9:91:manual");
}

/// The reasons in the order they are told: of the project before its asset.
#[test]
fn what_cannot_be_a_primary_image_changes_nothing() {
    let mut db = assets();
    choose(&db, 9, 90, "manual");
    choose(&db, 8, 80, "manual");
    for (project, asset, code) in [
        (6, 90, PROJECT_NOT_FOUND),
        (8, 80, PROJECT_ARCHIVED),
        (9, 1, ASSET_NOT_FOUND),
        (9, 70, ASSET_NOT_FOUND),
        (9, 92, ASSET_MISSING),
        (9, 93, NEEDS_PROBE),
        (9, 94, ASSET_UNSUPPORTED),
    ] {
        assert_eq!(db.write(|w| w.select_primary_image(project, asset)), Err(Refusal::code(code)), "{project} {asset}");
    }
    assert_eq!(stored(&db), "8:80:manual,9:90:manual");
}

#[test]
fn a_primary_image_is_cleared_only_while_it_is_the_one_expected() {
    let mut db = assets();
    choose(&db, 9, 90, "automatic");
    choose(&db, 8, 80, "manual");
    for (project, asset, code) in [(6, 90, PROJECT_NOT_FOUND), (8, 80, PROJECT_ARCHIVED), (9, 91, STALE_CLEAR), (7, 90, STALE_CLEAR)] {
        assert_eq!(db.write(|w| w.clear_primary_image(project, asset)), Err(Refusal::code(code)), "{project} {asset}");
    }
    assert_eq!(stored(&db), "8:80:manual,9:90:automatic");
    assert_eq!(db.write(|w| w.clear_primary_image(9, 90)), Ok(Selected { changed: true, project: Some(9) }));
    assert_eq!(db.write(|w| w.clear_primary_image(9, 90)), Err(Refusal::code(STALE_CLEAR)));
    assert_eq!((stored(&db).as_str(), db.number("SELECT COUNT(*) FROM assets")), ("8:80:manual", 7));
}

#[test]
fn a_selection_is_told_of_every_project_that_exists() {
    let db = assets();
    choose(&db, 9, 92, "automatic");
    let image = |project| told(&db, |store, out| store.browse_primary_image(out, project));
    assert_eq!(image(9), [json!([13, 9, 92, "automatic", 92, 9, "c.png", "c.png", "png", "image/png", 0, 1, "then", null, 0])]);
    let none = image(8);
    assert_eq!((&none[0][1], none.len()), (&json!(8), 1));
    assert!(none[0].as_array().unwrap()[2..].iter().all(Value::is_null), "{none:?}");
    assert_eq!(image(6), [] as [Value; 0]);
}

#[test]
fn named_assets_are_told_once_each_with_their_project_in_the_order_of_a_page() {
    let db = assets();
    let named = |assets: &[i64]| told(&db, |store, out| store.browse_named_assets(out, assets));
    let rows = named(&[93, 70, 1, 91, 80, 92, 90, 90]);
    let shown: Vec<_> = rows.iter().map(|row| (row[1].as_i64().unwrap(), row[12].as_str().unwrap(), row[13].as_i64().unwrap())).collect();
    // By project title, then by filename whatever its case; archived projects
    // and missing assets included.
    assert_eq!(shown, [(80, "a", 1), (70, "p", 0), (90, "q", 0), (91, "q", 0), (92, "q", 0), (93, "q", 0)]);
    assert_eq!(rows[4], json!([6, 92, 9, "c.png", "c.png", "png", "image/png", 0, 1, "then", null, 0, "q", 0]));
    assert_eq!(named(&[]), [] as [Value; 0]);
}

/// As many as one read is asked, which is more than a statement could bind
/// one by one.
#[test]
fn many_named_assets_are_one_read() {
    let db = assets();
    let conn = db.conn();
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 40999)
         INSERT INTO assets (id, project_id, relative_path, filename, extension) SELECT i, 9, i || '.png', i || '.png', 'png' FROM n;",
    )
    .unwrap();
    let every: Vec<i64> = (1000..41_000).collect();
    assert_eq!(told(&db, |store, out| store.browse_named_assets(out, &every)).len(), every.len());
}

#[test]
fn the_categories_of_a_project_follow_its_record_disabled_ones_included() {
    let db = assets();
    db.conn()
        .execute_batch(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES
                 (1, 9, 'Second', 'second', 2, 0), (2, 9, 'First', 'first', 1, 1), (3, 7, 'Other', 'other', 1, 1);",
        )
        .unwrap();
    let categories = |project, asked| told(&db, |store, out| store.browse_project_categories(out, project, asked));
    let rows = categories(9, None);
    assert_eq!((&rows[0][0], &rows[0][1], rows.len()), (&json!(2), &json!(9), 3));
    assert_eq!(rows[1..], [json!([3, 2, "First", "first", 1, 1]), json!([3, 1, "Second", "second", 2, 0])]);
    // Its own category and one nobody has are no other project's.
    assert_eq!((categories(9, Some(1)).len(), categories(9, Some(4)).len()), (3, 3));
    assert_eq!(categories(9, Some(3))[3], json!([16, 7, "p"]));
    assert_eq!(categories(6, None), [] as [Value; 0]);
}
