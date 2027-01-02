//! What processing reads of the catalogue, against a real database with the
//! application's own schema. The other reads are tested where what they tell
//! is presented (`tests/native-catalogue-client.test.js`).

use serde_json::{Value, json};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// Project 9 with files in its own directory, in `Final` and beneath it, and
/// in directories whose names only begin alike or differ by case; one of them
/// missing, and one of project 7.
fn assets() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "DELETE FROM assets;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, is_present) VALUES
                 (90, 9, 'root.png', 'root.png', 'png', 1), (91, 9, 'Final/b.png', 'b.png', 'png', 1), (92, 9, 'Final/A.png', 'A.png', 'png', 1),
                 (93, 9, 'Final/sub/c.png', 'c.png', 'png', 1), (94, 9, 'Final/gone.png', 'gone.png', 'png', 0),
                 (95, 9, 'Finale/d.png', 'd.png', 'png', 1), (96, 9, 'final/e.png', 'e.png', 'png', 1), (97, 9, 'Fin_l/f.png', 'f.png', 'png', 1),
                 (98, 9, 'Été/a.png', 'a.png', 'png', 1), (99, 9, 'Final0.png', 'Final0.png', 'png', 1), (100, 9, 'Final-1/h.png', 'h.png', 'png', 1),
                 (70, 7, 'Final/z.png', 'z.png', 'png', 1);",
        )
        .unwrap();
    db
}

fn told(db: &Db, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| read(&store, out))
}

fn ids(rows: &[Value], kind: u8) -> Vec<i64> {
    rows.iter().filter(|row| row[0] == json!(kind)).map(|row| row[1].as_i64().unwrap()).collect()
}

fn scope(db: &Db, project: i64, assets: &[i64], directories: &[(&str, bool)]) -> Vec<Value> {
    let directories: Vec<(String, bool)> = directories.iter().map(|(path, beneath)| ((*path).to_owned(), *beneath)).collect();
    told(db, |store, out| store.browse_processing_scope(out, project, assets, &directories))
}

#[test]
fn a_directory_is_told_by_whole_names_with_or_without_what_is_beneath_it() {
    let db = assets();
    let of = |directories: &[(&str, bool)]| ids(&scope(&db, 9, &[], directories), tag::ASSET);
    // By filename whatever its case, then by id; what is missing is left out.
    assert_eq!(of(&[("Final", false)]), [92, 91]);
    assert_eq!(of(&[("Final", true)]), [92, 91, 93]);
    assert_eq!(of(&[("Final/sub", false)]), [93]);
    assert_eq!(of(&[("Été", false)]), [98]);
    assert_eq!(of(&[("Fin", true)]), [] as [i64; 0]);
    assert_eq!(of(&[("Fin%", true), ("absent", true)]), [] as [i64; 0]);
    // The project's own directory.
    assert_eq!(of(&[("", false)]), [99, 90]);
    assert_eq!(of(&[("", true)]), [92, 98, 91, 93, 95, 96, 97, 99, 100, 90]);
    assert_eq!(of(&[("", false), ("Final", false), ("Final", false), ("Final/sub", true)]), [92, 91, 93, 99, 90]);
    assert_eq!(of(&[]), [] as [i64; 0]);
}

#[test]
fn a_scope_tells_each_asset_once_with_the_project_and_its_categories() {
    let db = assets();
    // Named ones of whatever project and present or not, one of them in a
    // directory as well.
    let rows = scope(&db, 9, &[94, 70, 91, 1, 91], &[("Final", false), ("Final", true)]);
    assert_eq!(ids(&rows, tag::ASSET), [92, 91, 93, 94, 70]);
    assert_eq!((ids(&rows, tag::PROJECT), rows[0][0].clone()), (vec![9], json!(tag::PROJECT)));
    let categories = told(&db, |store, out| store.categories(out, 9));
    assert_eq!(rows.iter().filter(|row| row[0] == json!(tag::CATEGORY)).cloned().collect::<Vec<_>>(), categories);

    let store = Store::open(&db.path).unwrap();
    let columns: Vec<String> = store.conn.prepare("SELECT name FROM pragma_table_info('assets')").unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    let named: Vec<&str> = PROCESSED_COLUMNS.split(',').map(|column| column.trim().strip_prefix("a.").unwrap()).collect();
    let mut left: Vec<&String> = columns.iter().filter(|column| !named.contains(&column.as_str())).collect();
    left.sort_unstable();
    assert_eq!(left, ["generated_output_provenance"], "every other column is told");
    assert!(rows.iter().filter(|row| row[0] == json!(tag::ASSET)).all(|row| row.as_array().unwrap().len() == 1 + named.len()));

    // Without the project nothing of its directories, but what was named.
    let rows = scope(&db, 6, &[91], &[("", true)]);
    assert_eq!((ids(&rows, tag::PROJECT), ids(&rows, tag::ASSET)), (vec![], vec![91]));
}

/// More of both than one statement could bind, or join by `OR`, one by one.
#[test]
fn many_assets_and_directories_are_one_read() {
    let db = assets();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 40999)
             INSERT INTO assets (id, project_id, relative_path, filename, extension) SELECT i, 9, 'many/' || i || '.png', i || '.png', 'png' FROM n;",
        )
        .unwrap();
    let every: Vec<i64> = (1000..41_000).collect();
    let mut found = ids(&scope(&db, 9, &every, &[]), tag::ASSET);
    found.sort_unstable();
    assert!(found == every, "{} of {}", found.len(), every.len());
    let directories: Vec<(String, bool)> = (0..2000).map(|n| (format!("d{n}"), true)).chain([("Final".to_owned(), true)]).collect();
    let rows = told(&db, |store, out| store.browse_processing_scope(out, 9, &[], &directories));
    assert_eq!(ids(&rows, tag::ASSET), [92, 91, 93]);
}

#[test]
fn destinations_tell_what_is_recorded_at_exactly_those_paths() {
    let db = assets();
    let digest = "ab".repeat(32);
    db.conn()
        .execute_batch(&format!(
            "UPDATE assets SET generated_by = 'watermark', generated_source_asset_id = 90, generated_output_provenance = 'v1:12:34' WHERE id = 91;
             UPDATE assets SET generated_source_asset_id = NULL WHERE id = 92;
             INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes, output_provenance) VALUES
                 (9, 'Final/set.cbz', 'archive-cbz', 'archives', '{digest}', 7, 'v1:56:78'), (7, 'Final/other.cbz', 'archive-cbz', 'archives', '{digest}', 7, NULL);
             INSERT INTO releases (id, project_id, title, published_date) VALUES (500, 9, 'out', '2026-05-01'), (501, 9, 'draft', NULL), (502, 9, 'again', '2026-06-01');
             INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES
                 (500, 91, 'primary', 0), (502, 91, 'primary', 0), (501, 92, 'primary', 0), (500, 93, 'primary', 1);",
        ))
        .unwrap();
    let paths = ["Final/b.png", "Final/A.png", "final/A.png", "Final/z.png", "Final/gone.png", "Final/set.cbz", "Final/other.cbz", "Final"];
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    let rows = told(&db, |store, out| store.browse_processing_destinations(out, 9, &paths, &[90, 91, 92, 70]));
    // Of this project alone, spelled as recorded, present or not.
    assert_eq!(ids(&rows, tag::ASSET), [91, 92, 94]);
    let recorded = |id: i64| {
        let row = rows.iter().find(|row| row[0] == json!(tag::ASSET) && row[1] == json!(id)).unwrap().as_array().unwrap();
        (row[row.len() - 2].clone(), row[row.len() - 1].clone())
    };
    assert_eq!((recorded(91), recorded(92)), ((json!("v1:12:34"), json!(1)), (Value::Null, json!(0))));
    let artifacts: Vec<&Value> = rows.iter().filter(|row| row[0] == json!(tag::ARTIFACT)).collect();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].as_array().unwrap()[2..11], [json!(9), json!("Final/set.cbz"), json!("archive-cbz"), json!("archives"), Value::Null, Value::Null, json!(digest), json!(7), json!("v1:56:78")]);
    // Once each, and only those asked about that a published release has.
    assert_eq!(ids(&rows, tag::PUBLISHED), [91]);
    assert_eq!(told(&db, |store, out| store.browse_processing_destinations(out, 9, &[], &[])), [] as [Value; 0]);
}
