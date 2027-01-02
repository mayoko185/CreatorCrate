use serde_json::json;

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// Watermarks 1 (managed), 2 and 3 (discovered; 3 missing since).
fn db() -> Db {
    let db = Db::new();
    let sha = "a".repeat(64);
    db.conn()
        .execute_batch(&format!(
            "INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height, created_at, updated_at) VALUES (1, 'Mine', 'wm-1', '{sha}', 3, 4, 'c', 'u');
             INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height, created_at, updated_at, source_relative_path, source_present)
                 VALUES (2, 'source:2', 's-2', '{sha}', 5, 6, 'c', 'u', 'b/logo.png', 1), (3, 'source:3', 's-3', '{sha}', 7, 8, 'c', 'u', 'A.png', 0),
                        (4, 'source:4', 's-4', '{sha}', 9, 9, 'c', 'u', 'B/a.png', 1);
             INSERT INTO watermark_scale_maps (id, display_name, system_key, definition_json, updated_at)
                 VALUES (7, 'Reference', '{CANONICAL_KEY}', '{{\"default\": 0.10, \"10x9\":1}}', 'before');"
        ))
        .unwrap();
    db
}

#[test]
fn the_catalogue_is_what_the_last_scan_found_and_one_is_told_whatever_it_is() {
    let db = db();
    assert_eq!(
        records(|out| db.store.browse_watermarks(out, None)),
        [
            json!([tag::WATERMARK, 4, "source:4", 9, 9, "c", "u", "B/a.png", 1, "s-4", "a".repeat(64)]),
            json!([tag::WATERMARK, 2, "source:2", 5, 6, "c", "u", "b/logo.png", 1, "s-2", "a".repeat(64)])
        ]
    );
    assert_eq!(records(|out| db.store.browse_watermarks(out, Some(3)))[0][8], json!(0));
    assert_eq!(records(|out| db.store.browse_watermarks(out, Some(1)))[0][7], json!(null));
    assert!(records(|out| db.store.browse_watermarks(out, Some(9))).is_empty());
}

/// The Watermark at `path`: id, name, storage key, first byte of its digest,
/// size, whether it is present, and whether it was ever seen and is missing.
fn at(db: &Db, path: &str) -> String {
    db.text(&format!(
        "SELECT id || ' ' || display_name || ' ' || storage_key || ' ' || substr(sha256, 1, 2) || ' ' || width || 'x' || height || ' ' || source_present
             || iif(source_last_seen_at IS NULL, '', ' seen') || iif(source_missing_at IS NULL, '', ' missing')
         FROM watermarks WHERE source_relative_path = '{path}'"
    ))
    .unwrap()
}

fn found(path: &str, content: u8, (width, height): (u32, u32)) -> Found {
    Found { path: path.to_owned(), sha256: [content; 32], width, height }
}

#[test]
fn what_a_scan_found_is_recorded_by_its_path_and_nothing_else_of_it_changes() {
    let mut db = db();
    db.conn().execute_batch("UPDATE watermarks SET display_name = 'Given' WHERE id = 2").unwrap();
    assert_eq!(db.write(|w| w.choose_watermark(Some(2))), Ok(true));
    let changes = |added, updated, restored, removed, total| Reconciled { added, updated, restored, removed, total };
    let retained = ["B/a.png".to_owned()];

    // One with the same content, one that is back with another, a new one, and
    // one that is there but could not be read.
    let first = [found("b/logo.png", 0xaa, (5, 6)), found("A.png", 0xbb, (7, 8)), found("new/é.png", 0xcc, (1, 2))];
    assert_eq!(db.write(|w| w.reconcile_watermarks(&first, &retained)), changes(1, 0, 1, 0, 3));
    assert_eq!(at(&db, "b/logo.png"), "2 Given s-2 aa 5x6 1 seen");
    assert_eq!(at(&db, "A.png"), "3 source:3 s-3 bb 7x8 1 seen");
    assert_eq!(at(&db, "B/a.png"), "4 source:4 s-4 aa 9x9 1", "its record is as it was");
    // The name and the storage key are those the application has always made of
    // a path: the digest of its text, as far as 32 digits.
    let digest = &lower_hex(&Sha256::digest("new/é.png".as_bytes()))[..32];
    assert_eq!(at(&db, "new/é.png"), format!("5 source:{digest} source-{digest} cc 1x2 1 seen"));

    // Another content or size alone; missing ones are marked once, and when.
    let second = [found("b/logo.png", 0xab, (5, 6)), found("new/é.png", 0xcc, (2, 2))];
    assert_eq!(db.write(|w| w.reconcile_watermarks(&second, &[])), changes(0, 2, 0, 2, 2));
    assert_eq!(at(&db, "A.png"), "3 source:3 s-3 bb 7x8 0 seen missing");
    assert_eq!(at(&db, "B/a.png"), "4 source:4 s-4 aa 9x9 0 missing");
    db.conn().execute_batch("UPDATE watermarks SET source_missing_at = 'then' WHERE id = 3").unwrap();
    assert_eq!(db.write(|w| w.reconcile_watermarks(&[], &[])), changes(0, 0, 0, 2, 0));
    assert_eq!(db.text("SELECT source_missing_at FROM watermarks WHERE id = 3").unwrap(), "then");
    assert_eq!(db.write(|w| w.reconcile_watermarks(&second, &[])), changes(0, 0, 2, 0, 2));
    assert_eq!(at(&db, "b/logo.png"), "2 Given s-2 ab 5x6 1 seen");
    // The managed one is no file a scan finds, and the choice outlives it all.
    assert_eq!(db.text("SELECT display_name || width FROM watermarks WHERE id = 1").unwrap(), "Mine3");
    assert_eq!(db.text(&format!("SELECT value FROM app_meta WHERE key = '{DEFAULT_KEY}'")).unwrap(), "2");
}

#[test]
fn however_many_are_gone_each_is_marked_and_paths_are_told_apart_exactly() {
    let mut db = db();
    let many: Vec<Found> = (0..3 * MISSING + 5).map(|n| found(&format!("m/{n}.png"), 1, (1, 1))).collect();
    db.write(|w| w.reconcile_watermarks(&many, &[]));
    // Paths that differ in case alone are two.
    let left = [found("m/7.png", 1, (1, 1)), found("M/7.png", 1, (1, 1))];
    let done = db.write(|w| w.reconcile_watermarks(&left, &[]));
    assert_eq!(done, Reconciled { added: 1, removed: many.len() as i64 - 1, total: 2, ..Reconciled::default() });
    assert_eq!(db.text("SELECT group_concat(source_relative_path) FROM watermarks WHERE source_present = 1").unwrap(), "m/7.png,M/7.png");
}

#[test]
fn the_default_is_a_known_choice_or_none() {
    let mut db = db();
    let told = |db: &Db| records(|out| db.store.browse_default_watermark(out))[0][1].clone();
    assert_eq!(told(&db), json!(null));
    assert_eq!(db.write(|w| w.choose_watermark(Some(2))), Ok(true));
    assert_eq!(db.write(|w| w.choose_watermark(Some(2))), Ok(false));
    assert_eq!((told(&db), db.text(&format!("SELECT value FROM app_meta WHERE key = '{DEFAULT_KEY}'")).unwrap()), (json!(2), "2".to_owned()));
    for refused in [3, 9] {
        assert_eq!(db.write(|w| w.choose_watermark(Some(refused))).unwrap_err().code, NOT_FOUND);
    }
    assert_eq!(told(&db), json!(2), "a refused choice changes nothing");
    assert_eq!((db.write(|w| w.choose_watermark(None)), db.write(|w| w.choose_watermark(None))), (Ok(true), Ok(false)));
    for stored in ["", "0", "02", "-1", "1.0", "9007199254740992", "x"] {
        db.conn().execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [DEFAULT_KEY, stored]).unwrap();
        assert_eq!(told(&db), json!(null), "{stored:?}");
    }
}

#[test]
fn the_canonical_scale_map_is_replaced_and_told_in_order() {
    let mut db = db();
    let told = |db: &Db| records(|out| db.store.browse_scale_maps(out, true));
    assert_eq!(told(&db)[0][6], json!(r#"{"10x9":1,"default":0.1}"#));
    // The same definition, however it is written, is not written again.
    assert_eq!(db.write(|w| w.replace_scale_map(None, r#"{"default":0.1,"10x9":1.0}"#)), Ok((ScaleMap { id: 7, entries: 2 }, false)));
    assert_eq!(db.text("SELECT updated_at FROM watermark_scale_maps WHERE id = 7").unwrap(), "before");
    assert_eq!(db.write(|w| w.replace_scale_map(None, r#"{"9x9":2,"8x100":3}"#)), Ok((ScaleMap { id: 7, entries: 2 }, true)));
    assert_eq!(db.text("SELECT definition_json FROM watermark_scale_maps WHERE id = 7").unwrap(), r#"{"8x100":3,"9x9":2}"#);
    assert_eq!(db.write(|w| w.replace_scale_map(None, "{}")).unwrap().0.entries, 0);
    let code = |decided: Decided<(ScaleMap, bool)>| decided.unwrap_err().code;
    assert_eq!(code(db.write(|w| w.replace_scale_map(None, r#"{"9x9":0}"#))), "INVALID_SCALE_MAP");
    db.conn().execute("UPDATE watermark_scale_maps SET definition_json = '[]'", []).unwrap();
    assert_eq!(told(&db)[0][6], json!(null));
    assert_eq!(code(db.write(|w| w.replace_scale_map(None, "{}"))), MAP_INVALID);
    db.conn().execute("DELETE FROM watermark_scale_maps", []).unwrap();
    assert_eq!(code(db.write(|w| w.replace_scale_map(None, "{}"))), MAP_NOT_FOUND);
    assert!(told(&db).is_empty());
}

#[test]
fn other_scale_maps_are_added_named_and_deleted_while_unused() {
    let mut db = db();
    let map = db.write(|w| w.add_scale_map(" Prints ", r#"{"1x1":2}"#)).unwrap();
    assert_eq!(db.write(|w| w.add_scale_map("PRINTS", "{}")).unwrap_err().code, "SCALE_MAP_NAME_CONFLICT");
    assert_eq!(db.write(|w| w.add_scale_map("", "{}")).unwrap_err().code, "INVALID_SCALE_MAP_NAME");
    assert_eq!(db.write(|w| w.add_scale_map("Other", "null")).unwrap_err().code, "INVALID_SCALE_MAP");
    assert_eq!(db.write(|w| w.rename_scale_map(map.id, "Posters")), Ok(()));
    assert_eq!(db.write(|w| w.rename_scale_map(map.id, "reference")).unwrap_err().code, "SCALE_MAP_NAME_CONFLICT");
    assert_eq!(db.write(|w| w.replace_scale_map(Some(map.id), "{}")).unwrap().0, ScaleMap { id: map.id, entries: 0 });
    let names: Vec<_> = records(|out| db.store.browse_scale_maps(out, false)).iter().map(|record| record[2].clone()).collect();
    assert_eq!(names, [json!("Posters"), json!("Reference")]);

    // The canonical one, and one a preset still refers to, stay.
    db.conn()
        .execute("INSERT INTO processing_presets (operation_type, display_name, config_json, scale_map_id) VALUES ('watermark', 'w', '{}', ?1)", [map.id])
        .unwrap();
    for used in [7, map.id] {
        assert_eq!(db.write(|w| w.delete_scale_map(used)).unwrap_err().code, "SCALE_MAP_IN_USE");
    }
    db.conn().execute("DELETE FROM processing_presets", []).unwrap();
    assert_eq!(db.write(|w| w.delete_scale_map(map.id)), Ok(()));
    assert_eq!(db.write(|w| w.delete_scale_map(map.id)).unwrap_err().code, MAP_NOT_FOUND);
}
