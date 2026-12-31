//! Batches end to end: real files, the application's own schema, a real engine
//! and its write owner.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::*;
use crate::assets::tests::{Fixture, PROJECT, change, ended, into, rename};
use crate::jobs::JobState;
use crate::persistence::assets::batch::Codes;
use crate::projects::storage::fault;

const ART: i64 = 3;
const DONE: (&str, Option<&str>) = ("done", None);

pub(crate) fn moves(assets: &[i64], category: Option<i64>) -> Value {
    json!({ "operation": "move_batch", "project": PROJECT, "assets": assets, "category": category })
}

pub(crate) fn copies(assets: &[i64], category: Option<i64>) -> Value {
    json!({ "operation": "copy_batch", "project": PROJECT, "assets": assets, "category": category })
}

pub(crate) fn deletes(assets: &[i64]) -> Value {
    json!({ "operation": "delete_batch", "project": PROJECT, "assets": assets })
}

pub(crate) fn renames(names: &[(i64, &str)]) -> Value {
    let (assets, names): (Vec<i64>, Vec<&str>) = names.iter().copied().unzip();
    json!({ "operation": "rename_batch", "project": PROJECT, "assets": assets, "names": names })
}

fn plans(names: &[(i64, &str)]) -> Value {
    let mut asked = renames(names);
    asked["operation"] = json!(PLAN);
    asked
}

/// What keeps each file of a planned renaming from its new name.
fn codes(told: &Value) -> Vec<Option<String>> {
    let legend = told["legend"].as_array().unwrap();
    let places = base64::engine::general_purpose::STANDARD.decode(told["codes"].as_str().unwrap()).unwrap();
    places.into_iter().map(|place| (place > 0).then(|| legend[usize::from(place) - 1].as_str().unwrap().to_owned())).collect()
}

/// `a.png`, `b.png` and `art/c.png`, as assets 1 to 3.
fn three() -> Fixture {
    let fx = Fixture::new();
    for (id, path) in [(1, "a.png"), (2, "b.png"), (3, "art/c.png")] {
        fx.asset(id, path);
    }
    fx
}

/// Nothing but the project's own directories is left in it.
fn no_residue(fx: &Fixture) {
    let hidden = std::fs::read_dir(fx.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".creatorcrate-") && name != ".creatorcrate-owner")
        .collect::<Vec<_>>();
    assert_eq!(hidden, Vec::<String>::new());
}

/// Has every change of a row of `assets` fail from now on.
fn unwritable(fx: &Fixture) {
    for change in ["UPDATE", "INSERT", "DELETE"] {
        fx.sql(&format!("CREATE TRIGGER refuse_{change} BEFORE {change} ON assets BEGIN SELECT RAISE(ABORT, 'refused'); END"));
    }
}

#[test]
fn files_move_together_and_their_assets_stay_the_same() {
    let fx = three();
    let told = fx.run(&moves(&[2, 1], Some(ART)));
    assert_eq!((ended(&told), &told["count"], &told["operation"]), (DONE, &json!(2), &json!("move_batch")), "{told}");
    assert_eq!(fx.files(), ["art/a.png=a.png", "art/b.png=b.png", "art/c.png=art/c.png"]);
    assert_eq!(fx.rows(), ["1 art/a.png 3 1", "2 art/b.png 3 1", "3 art/c.png 3 1"]);
    assert_eq!(ended(&fx.run(&moves(&[3, 1], None))), DONE);
    assert_eq!(fx.rows(), ["1 a.png - 1", "2 art/b.png 3 1", "3 c.png - 1"]);
    assert_eq!(fx.operations(), ["settled completed 1"; 2]);
    assert_eq!(
        fx.events(),
        ["info asset.bulk_moved {\"assetCount\":2,\"destinationCategoryId\":3}", "info asset.bulk_moved {\"assetCount\":2,\"destinationCategoryId\":null}"]
    );
    assert_eq!(fx.db.number("SELECT count(*) FROM native_registration_receipts"), 2);
}

#[test]
fn copies_are_made_beside_their_files_and_told_by_their_new_ids() {
    let fx = three();
    fx.sql("UPDATE assets SET source_animated = 1, source_generation = 7 WHERE id = 1");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(fx.root().join("a.png"), std::fs::Permissions::from_mode(0o640)).unwrap();
    let told = fx.run(&copies(&[1, 2], Some(ART)));
    assert_eq!((ended(&told), &told["count"]), (DONE, &json!(2)), "{told}");
    let id = |path: &str| fx.db.number(&format!("SELECT id FROM assets WHERE project_id = 20 AND relative_path = '{path}'"));
    let (first, second) = (id("art/a.png"), id("art/b.png"));
    // Each as the difference from the one before, twice, seven bits to a byte.
    assert_eq!(second, first + 1);
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(told["ids"].as_str().unwrap()).unwrap(), [(2 * first % 128) as u8 | 128, (2 * first / 128) as u8, 2]);
    assert_eq!(fx.files(), ["a.png=a.png", "art/a.png=a.png", "art/b.png=b.png", "art/c.png=art/c.png", "b.png=b.png"]);
    assert_eq!(fx.rows(), ["1 a.png - 1", "2 b.png - 1", "3 art/c.png 3 1", &format!("{first} art/a.png 3 1"), &format!("{second} art/b.png 3 1")]);
    let row = |id: i64| fx.db.text(&format!(
        "SELECT filename || ' ' || extension || ' ' || mime_type || ' ' || nested_path || ' ' || size_bytes || ' ' || coalesce(source_animated, '-') || ' ' || source_generation
             || ' ' || (last_seen_at IS NOT NULL AND missing_since IS NULL AND created_at IS NOT NULL) FROM assets WHERE id = {id}")).unwrap();
    assert_eq!((row(first), row(second)), ("a.png png image/png  5 1 0 1".to_owned(), "b.png png image/png  5 - 0 1".to_owned()));
    let copy = std::fs::metadata(fx.root().join("art/a.png")).unwrap();
    assert_eq!(copy.permissions().mode() & 0o777, 0o640);
    let modified = copy.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let recorded = crate::authentication::service::parse_iso_timestamp(&fx.db.text(&format!("SELECT modified_at FROM assets WHERE id = {first}")).unwrap()).unwrap();
    assert!((recorded as f64 / 1000.0 - modified).abs() < 0.001);
    assert_eq!(ended(&fx.run(&copies(&[3], None))), DONE);
    assert_eq!(
        fx.events(),
        ["info asset.bulk_copied {\"assetCount\":2,\"destinationCategoryId\":3}", "info asset.copied {\"assetCount\":1,\"destinationCategoryId\":null}"]
    );
    assert_eq!(fx.operations(), ["settled completed 1"; 2]);
    no_residue(&fx);
}

/// A file larger than what it is copied through, and one with nothing in it.
#[test]
fn a_copy_is_whole_whatever_its_size() {
    let fx = three();
    let large = "0123456789abcdef".repeat((2 * BUFFER_BYTES + 100) / 16);
    std::fs::write(fx.root().join("a.png"), &large).unwrap();
    std::fs::write(fx.root().join("b.png"), "").unwrap();
    assert_eq!(ended(&fx.run(&copies(&[1, 2], Some(ART)))), DONE);
    let copied = |name: &str| std::fs::read_to_string(fx.root().join(name)).unwrap();
    assert!(copied("art/a.png") == large && copied("art/b.png").is_empty());
    assert_eq!(fx.db.number("SELECT size_bytes FROM assets WHERE relative_path = 'art/a.png'"), large.len() as i64);
}

#[test]
fn deleted_files_are_gone_with_everything_that_referred_to_their_assets() {
    let fx = three();
    fx.sql(
        "INSERT INTO releases (id, project_id, title) VALUES (6, 20, 'r');
         INSERT INTO release_assets (release_id, asset_id) VALUES (6, 1), (6, 2);
         INSERT INTO asset_tags (asset_id, tag_id) VALUES (1, 2);",
    );
    let told = fx.run(&deletes(&[3, 1]));
    assert_eq!((ended(&told), &told["count"]), (DONE, &json!(2)), "{told}");
    assert_eq!((fx.files(), fx.rows()), (vec!["b.png=b.png".to_owned()], vec!["2 b.png - 1".to_owned()]));
    assert_eq!(fx.db.number("SELECT (SELECT count(*) FROM release_assets) * 10 + (SELECT count(*) FROM asset_tags)"), 10);
    assert_eq!(ended(&fx.run(&deletes(&[2]))), DONE);
    assert_eq!(fx.events(), ["info asset.bulk_deleted {\"assetCount\":2}", "info asset.deleted {\"assetCount\":1}"]);
    assert_eq!(fx.operations(), ["settled completed 1"; 2]);
    no_residue(&fx);
}

/// What the application told of each, in the order it looked.
#[test]
fn what_is_in_the_way_refuses_all_of_a_batch_as_the_application_refused_it() {
    let fx = three();
    for (id, path) in [(4, "gone.png"), (5, "link.png"), (6, "folder"), (7, "art/a.png"), (8, "art/deep/b.png")] {
        fx.asset(id, path);
    }
    let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, fx.root().join(at)).unwrap();
    for gone in ["gone.png", "link.png", "folder"] {
        std::fs::remove_file(fx.root().join(gone)).unwrap();
    }
    link("a.png", "link.png");
    link("art", "linked");
    std::fs::create_dir(fx.root().join("folder")).unwrap();
    std::fs::write(fx.root().join("art/unrecorded.png"), "there").unwrap();
    std::fs::write(fx.root().join("unrecorded.png"), "here").unwrap();
    fx.sql(
        "INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (10, 20, 'missing.png', 'missing.png', 0), (11, 20, 'linked/c.png', 'c.png', 1),
             (12, 20, 'unrecorded.png', 'unrecorded.png', 1);
         INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (30, 20, 'L', 'linked', 9, 1);
         INSERT INTO releases (id, project_id, title, published_date) VALUES (6, 20, 'r', '2026-01-01'), (7, 20, 'not yet', NULL);
         INSERT INTO release_assets (release_id, asset_id) VALUES (6, 2), (7, 1);",
    );
    let before = (fx.files(), fx.rows());
    let mut stale = deletes(&[1]);
    stale["reviewed"] = json!(["v1.other"]);
    let elsewhere = |mut asked: Value, project: i64| {
        asked["project"] = json!(project);
        asked
    };
    type Batch = fn(&[i64], Option<i64>) -> Value;
    let both: [(Batch, Codes); 2] = [(moves, Kind::Move.codes()), (copies, Kind::Copy.codes())];
    let mut cases = Vec::new();
    for (batch, codes) in both {
        cases.extend([
            (batch(&[1, 1], Some(ART)), codes.precheck),
            (batch(&[2, 90], Some(ART)), codes.precheck),
            (batch(&[2, 99], Some(ART)), codes.precheck),
            (batch(&[2, 10], Some(ART)), codes.precheck),
            (batch(&[2], Some(77)), codes.precheck),
            (batch(&[2], Some(4)), codes.precheck),
            (batch(&[2], Some(5)), codes.precheck),
            (batch(&[2], Some(30)), "PROJECT_DIRECTORY_UNSAFE"),
            (batch(&[2, 8], Some(ART)), codes.duplicate),
            // The one in the way comes before two of one name do.
            (batch(&[10, 2, 8], Some(ART)), codes.precheck),
            (batch(&[2, 8, 10], Some(ART)), codes.duplicate),
            (batch(&[2, 1], Some(ART)), codes.conflict),
            (batch(&[2, 12], Some(ART)), codes.conflict),
            (batch(&[2, 4], Some(ART)), codes.precheck),
            (batch(&[2, 5], Some(ART)), codes.precheck),
            (batch(&[2, 6], Some(ART)), codes.precheck),
            (batch(&[11], None), "SOURCE_PATH_UNSAFE"),
            (elsewhere(batch(&[1], None), 77), "PROJECT_NOT_FOUND"),
            (elsewhere(batch(&[1], None), 8), "PROJECT_ARCHIVED"),
            (elsewhere(batch(&[90], None), 9), "PROJECT_DIRECTORY_UNSAFE"),
        ]);
    }
    cases.extend([
        (moves(&[1, 2], None), "BATCH_PRECHECK_FAILED"),
        // A copy is a new asset, so its own file is in its way.
        (copies(&[1], None), "COPY_DESTINATION_CONFLICT"),
        (deletes(&[1, 1]), "DELETE_PRECHECK_FAILED"),
        (deletes(&[1, 2]), "DELETE_PUBLISHED_RELEASE_ASSET"),
        (deletes(&[90, 2]), "DELETE_PUBLISHED_RELEASE_ASSET"),
        (deletes(&[1, 90]), "DELETE_PRECHECK_FAILED"),
        (deletes(&[1, 10]), "DELETE_PRECHECK_FAILED"),
        (deletes(&[1, 4]), "DELETE_PRECHECK_FAILED"),
        (deletes(&[1, 5]), "DELETE_PRECHECK_FAILED"),
        (deletes(&[1, 11]), "DELETE_PRECHECK_FAILED"),
        (stale, "DELETE_STALE_ASSET"),
        (elsewhere(deletes(&[1]), 77), "PROJECT_NOT_FOUND"),
        (elsewhere(deletes(&[1]), 8), "PROJECT_ARCHIVED"),
    ]);
    for (asked, code) in cases {
        let told = fx.run(&asked);
        assert_eq!(ended(&told), ("refused", Some(code)), "{asked}: {told}");
    }
    assert_eq!((fx.files(), fx.rows()), before);
    assert!(fx.operations().is_empty() && fx.events().is_empty(), "nothing was ever begun");
}

#[test]
fn a_reviewed_asset_is_deleted_only_as_it_was_reviewed() {
    let fx = three();
    let token = |fx: &Fixture| {
        // The application's own derivation, over the row as it is.
        let (path, generation) = (fx.db.text("SELECT relative_path FROM assets WHERE id = 1").unwrap(), fx.db.number("SELECT source_generation FROM assets WHERE id = 1"));
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(format!("creatorcrate.asset-delete-review.v1\0{PROJECT}\x001\0\0{path}\0{generation}"));
        format!("v1.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest))
    };
    let reviewed = token(&fx);
    let mut asked = deletes(&[1]);
    asked["reviewed"] = json!([reviewed]);
    fx.sql("UPDATE assets SET source_generation = source_generation + 1 WHERE id = 1");
    assert_eq!(ended(&fx.run(&asked)), ("refused", Some("DELETE_STALE_ASSET")));
    // What changed only once its file stood aside refuses it too.
    asked["reviewed"] = json!([token(&fx)]);
    let path = fx.db.path.clone();
    fx.once("moved", move || {
        rusqlite::Connection::open(path).unwrap().execute_batch("UPDATE assets SET source_generation = source_generation + 1 WHERE id = 1").unwrap();
    });
    assert_eq!(ended(&fx.run(&asked)), ("refused", Some("DELETE_STALE_ASSET")));
    assert_eq!((fx.files().len(), fx.operations()), (3, vec!["settled compensated 1".to_owned()]));
    asked["reviewed"] = json!([token(&fx)]);
    assert_eq!(ended(&fx.run(&asked)), DONE);
    no_residue(&fx);
}

/// Names go round: in a chain, between two, among three, and beside one that
/// needs nobody's.
#[test]
fn files_take_each_others_names() {
    let fx = Fixture::new();
    for (id, name) in [(1, "a"), (2, "b"), (3, "c"), (4, "d"), (5, "e"), (6, "f"), (7, "g"), (8, "h")] {
        fx.asset(id, &format!("art/{name}.png"));
    }
    let asked = renames(&[(1, "b"), (2, "c"), (3, "x"), (4, "e"), (5, "d"), (6, "g"), (7, "h"), (8, "f")]);
    assert_eq!(codes(&fx.run(&{
        let mut plan = asked.clone();
        plan["operation"] = json!(PLAN);
        plan
    })), vec![None; 8]);
    assert!(fx.operations().is_empty(), "a plan records nothing");
    let told = fx.run(&asked);
    assert_eq!((ended(&told), &told["count"]), (DONE, &json!(8)), "{told}");
    assert_eq!(
        fx.files(),
        [
            "art/b.png=art/a.png", "art/c.png=art/b.png", "art/d.png=art/e.png", "art/e.png=art/d.png", "art/f.png=art/h.png", "art/g.png=art/f.png",
            "art/h.png=art/g.png", "art/x.png=art/c.png",
        ]
    );
    assert_eq!(
        fx.rows(),
        ["1 art/b.png 3 1", "2 art/c.png 3 1", "3 art/x.png 3 1", "4 art/e.png 3 1", "5 art/d.png 3 1", "6 art/g.png 3 1", "7 art/h.png 3 1", "8 art/f.png 3 1"]
    );
    assert_eq!(fx.events(), ["info asset.renamed {}"; 8]);
    // Eight files, and one more step for each of the two circles.
    assert_eq!(fx.db.number("SELECT count(*) FROM native_operation_items"), 10);
    assert_eq!(fx.operations(), ["settled completed 1"]);
    no_residue(&fx);
}

/// Files of one size and time are told apart by their numbers alone, forward
/// and back.
#[test]
fn files_that_look_alike_are_not_taken_for_each_other() {
    for fails in [false, true] {
        let fx = Fixture::new();
        for (id, path) in [(1, "a.png"), (2, "b.png"), (3, "c.png")] {
            fx.asset(id, path);
            std::fs::File::options().write(true).open(fx.root().join(path)).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)).unwrap();
        }
        if fails {
            unwritable(&fx);
        }
        let told = fx.run(&renames(&[(1, "b"), (2, "c"), (3, "a")]));
        if fails {
            assert_eq!(ended(&told), ("failed", None), "{told}");
            assert_eq!(fx.files(), ["a.png=a.png", "b.png=b.png", "c.png=c.png"]);
            assert_eq!(fx.operations(), ["settled compensated 1"]);
        } else {
            assert_eq!(ended(&told), DONE, "{told}");
            assert_eq!(fx.files(), ["a.png=c.png", "b.png=a.png", "c.png=b.png"]);
        }
        no_residue(&fx);
    }
}

#[test]
fn a_plan_tells_of_each_file_why_it_cannot_have_its_name() {
    let mut fx = Fixture::new();
    for (id, path) in [
        (1, "free.png"), (2, "same.png"), (3, "Case.png"), (4, "bad.png"), (5, "taken.png"), (6, "held.png"), (7, "gone.png"), (8, "one.png"), (9, "two.png"),
        (10, "stays.png"), (11, "wants.png"), (12, "after.png"), (13, "pending.png"), (14, "marker"), (15, "link.png"), (16, "folder"),
    ] {
        fx.asset(id, path);
    }
    std::fs::write(fx.root().join("there.png"), "there").unwrap();
    for gone in ["gone.png", "link.png", "folder"] {
        std::fs::remove_file(fx.root().join(gone)).unwrap();
    }
    std::os::unix::fs::symlink("free.png", fx.root().join("link.png")).unwrap();
    std::fs::create_dir(fx.root().join("folder")).unwrap();
    fx.sql("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (20, 20, 'recorded.png', 'recorded.png', 0)");
    let label = fx.composition.root_label().to_owned();
    fx.db.write(|w| {
        use crate::persistence::records::{Effect, NewItem, NewOperation, Phase};
        let id = OperationId::parse(&"b".repeat(32)).unwrap();
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "archive_create".to_owned(),
            project_id: Some(PROJECT),
            root_label: label.clone(),
            private_dir: "op".to_owned(),
            registration_context: None,
        })?;
        w.insert_item(&id, &NewItem { ordinal: 0, effect: Effect::Publish, path: "PENDING.png".to_owned(), source_path: None, registration_context: None })?;
        w.advance(&id, Phase::Preparing, Phase::Executing)?;
        w.admit_item(&id, 0)
    });
    let asked = plans(&[
        (1, "new"), (2, "same"), (3, "case"), (4, "a/b"), (5, "there"), (6, "recorded"), (7, "x"), (8, "Both"), (9, "both"), (10, "a:b"), (11, "stays"),
        (12, "wants"), (13, "y"), (14, ".creatorcrate-owner"), (15, "z"), (16, "w"), (77, "v"),
    ]);
    let told = fx.run(&asked);
    let expected = [
        None,
        Some("UNCHANGED_LOCATION"),
        Some("CASE_ONLY_RENAME_UNSUPPORTED"),
        Some("INVALID_FILENAME"),
        Some("DESTINATION_CONFLICT"),
        Some("DESTINATION_CONFLICT"),
        Some("SOURCE_MISSING"),
        Some("INTRA_BATCH_DESTINATION_CONFLICT"),
        Some("INTRA_BATCH_DESTINATION_CONFLICT"),
        Some("INVALID_FILENAME"),
        // It waits for a name that is not given up, and another one for its own.
        Some("DESTINATION_CONFLICT"),
        Some("DESTINATION_CONFLICT"),
        Some("NATIVE_PATH_PENDING"),
        Some("INVALID_FILENAME"),
        Some("SOURCE_SYMLINK"),
        Some("SOURCE_NOT_REGULAR"),
        Some("ASSET_NOT_FOUND"),
    ];
    assert_eq!(codes(&told), expected.map(|code| code.map(str::to_owned)), "{told}");
    // One of them refuses the renaming of all.
    assert_eq!(ended(&fx.run(&renames(&[(1, "new"), (5, "there")]))), ("refused", Some("DESTINATION_CONFLICT")));
    assert_eq!(ended(&fx.run(&renames(&[(1, "new"), (13, "y")]))), ("refused", Some("NATIVE_PATH_PENDING")));
    assert!(fx.files().contains(&"free.png=free.png".to_owned()));
}

/// Every file goes back, whatever ends the batch: what it was decided from, its
/// record, or the storage in the middle of it.
#[test]
fn nothing_is_changed_where_a_batch_does_not_come_to_its_end() {
    let kinds: [(&str, fn() -> Value); 4] = [
        ("move", || moves(&[1, 2], Some(ART))),
        ("copy", || copies(&[1, 2], Some(ART))),
        ("delete", || deletes(&[1, 2])),
        ("rename", || renames(&[(1, "b"), (2, "a")])),
    ];
    for (name, asked) in kinds {
        // The records cannot be changed.
        let fx = three();
        let before = (fx.files(), fx.rows());
        unwritable(&fx);
        let told = fx.run(&asked());
        let code = (name == "delete").then_some(DELETE_UNRECORDED);
        assert_eq!(ended(&told), ("failed", code), "{name}: {told}");
        assert_eq!(((fx.files(), fx.rows()), fx.operations()), (before.clone(), vec!["settled compensated 1".to_owned()]), "{name}");
        no_residue(&fx);

        // The project was archived once the first file had moved.
        let fx = three();
        let path = fx.db.path.clone();
        fx.once("moved", move || rusqlite::Connection::open(path).unwrap().execute_batch("UPDATE projects SET status = 'archived' WHERE id = 20").unwrap());
        assert_eq!(ended(&fx.run(&asked())), ("refused", Some("PROJECT_ARCHIVED")), "{name}");
        assert_eq!(((fx.files(), fx.rows()), fx.operations()), (before.clone(), vec!["settled compensated 1".to_owned()]), "{name}");
        no_residue(&fx);

        // The storage refuses the second file.
        let fx = three();
        let mut steps = 0;
        fault::arm(&fx.root(), "rename", move |_| {
            steps += 1;
            steps == 2
        });
        let told = fx.run(&asked());
        assert_eq!(ended(&told), ("failed", None), "{name}: {told}");
        assert_eq!(((fx.files(), fx.rows()), fx.operations()), (before.clone(), vec!["settled compensated 1".to_owned()]), "{name}");
        no_residue(&fx);
        assert!(fx.events().is_empty(), "{name}");
    }
}

/// Whatever takes a name at the last moment stays, and so does every file.
#[test]
fn what_appears_at_the_last_moment_is_not_replaced() {
    for without in [false, true] {
        for (asked, code) in [(moves(&[1, 2], Some(ART)), "BATCH_DESTINATION_CONFLICT"), (copies(&[1, 2], Some(ART)), "COPY_DESTINATION_CONFLICT")] {
            let fx = three();
            if without {
                fault::arm(&fx.root(), "without-noreplace", |_| true);
            }
            let at = fx.root().join("art/b.png");
            fx.once("moved", move || std::fs::write(at, "new").unwrap());
            assert_eq!(ended(&fx.run(&asked)), ("refused", Some(code)), "{without}");
            assert_eq!(fx.files(), ["a.png=a.png", "art/b.png=new", "art/c.png=art/c.png", "b.png=b.png"], "{without}");
            assert_eq!(fx.rows(), ["1 a.png - 1", "2 b.png - 1", "3 art/c.png 3 1"]);
            no_residue(&fx);
        }
    }
}

/// On storage that cannot refuse to replace, every kind does the same.
#[test]
fn batches_go_on_storage_without_a_rename_that_replaces_nothing() {
    let fx = three();
    fault::arm(&fx.root(), "without-noreplace", |_| true);
    assert_eq!(ended(&fx.run(&renames(&[(1, "b"), (2, "a")]))), DONE);
    assert_eq!(ended(&fx.run(&moves(&[1, 2], Some(ART)))), DONE);
    assert_eq!(ended(&fx.run(&copies(&[1, 3], None))), DONE);
    assert_eq!(ended(&fx.run(&deletes(&[2, 3]))), DONE);
    assert_eq!(fx.files(), ["art/b.png=a.png", "b.png=a.png", "c.png=art/c.png"]);
    no_residue(&fx);
}

/// A file that cannot go back is told so and stays protected; the others are
/// back.
#[test]
fn a_file_that_cannot_go_back_needs_recovery_and_holds_up_no_other() {
    for (asked, astray) in [(moves(&[1, 2], Some(ART)), "art/a.png=a.png"), (deletes(&[1, 2]), "0=a.png")] {
        let fx = three();
        unwritable(&fx);
        let at = fx.root().join("a.png");
        fx.once("moved", move || std::fs::write(at, "new here").unwrap());
        let told = fx.run(&asked);
        assert_eq!(told["outcome"], "recovery_required", "{told}");
        let files = fx.files();
        assert!(files.contains(&"a.png=new here".to_owned()) && files.contains(&"b.png=b.png".to_owned()), "{files:?}");
        assert!(files.iter().any(|file| file.ends_with(astray)), "{files:?}");
        assert_eq!(fx.operations(), ["attention - 0 pending"]);
        assert_eq!(fx.db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 1);
        fx.sql("DROP TRIGGER refuse_UPDATE; DROP TRIGGER refuse_INSERT; DROP TRIGGER refuse_DELETE");
        assert_eq!(ended(&fx.run(&rename(2, "d.png"))), DONE);
        assert_eq!(ended(&fx.run(&rename(1, "e.png"))), ("refused", Some("NATIVE_PATH_PENDING")));
    }
}

/// The assets are deleted, and one of their files cannot be: that is told, and
/// the file is not one a scan finds.
#[test]
fn a_deleted_file_that_stays_is_told_to_need_recovery() {
    let fx = three();
    fault::arm(&fx.root(), "discard", |name| name.ends_with("/1"));
    assert_eq!(fx.run(&deletes(&[1, 2]))["outcome"], "recovery_required");
    assert_eq!((fx.rows(), fx.operations()), (vec!["3 art/c.png 3 1".to_owned()], vec!["cleanup - 0".to_owned()]));
    let files = fx.files();
    assert!(files.len() == 2 && files[0].starts_with(".creatorcrate-delete-") && files[0].ends_with("/1=b.png"), "{files:?}");
    // Its name is anyone's.
    assert_eq!(ended(&fx.run(&into(3, None))), DONE);
    assert_eq!(ended(&fx.run(&rename(3, "b.png"))), DONE);
}

#[test]
fn a_commit_that_was_not_confirmed_is_recognized() {
    for lost in [&[true, false, false, false, false][..], &[false, true], &[false, false, true], &[true; 5], &[false, true, true, true, true]] {
        let kinds = [moves(&[1, 2], Some(ART)), copies(&[1, 2], Some(ART)), deletes(&[1, 2]), renames(&[(1, "b"), (2, "a")])];
        for asked in kinds {
            let fx = Fixture::losing(lost);
            for (id, path) in [(1, "a.png"), (2, "b.png")] {
                fx.asset(id, path);
            }
            let told = fx.run(&asked);
            assert_eq!((ended(&told), &told["count"]), (DONE, &json!(2)), "{lost:?} {asked}: {told}");
            assert!(fx.operations()[0].starts_with("settled completed") || fx.operations()[0].starts_with("cleanup"), "{lost:?} {asked}");
            assert_eq!(told["ids"].is_string(), asked["operation"] == "copy_batch");
            no_residue(&fx);
        }
    }
}

/// Work on other files goes on beside a batch; what concerns one of its names
/// is refused at once.
#[test]
fn a_batch_holds_up_only_what_concerns_its_files() {
    for asked in [moves(&[1, 2], Some(ART)), copies(&[1, 2], Some(ART)), deletes(&[1, 2]), renames(&[(1, "b"), (2, "a")])] {
        let fx = three();
        for (id, path) in [(4, "d.png"), (5, "e.png"), (6, "f.png")] {
            fx.asset(id, path);
        }
        let ((arrived, there), (go, wait)) = (channel(), channel::<()>());
        fx.once("moved", move || {
            arrived.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(20));
        });
        let first = fx.submit(&asked);
        there.recv_timeout(Duration::from_secs(20)).unwrap();
        let began = std::time::Instant::now();
        assert_eq!(ended(&fx.told(fx.submit(&rename(4, "g.png")))), DONE);
        assert_eq!(ended(&fx.told(fx.submit(&moves(&[5], Some(ART))))), DONE);
        assert_eq!(ended(&fx.told(fx.submit(&copies(&[3], None)))), DONE);
        for refused in [rename(2, "h.png"), moves(&[6, 2], Some(ART)), copies(&[2], Some(ART)), deletes(&[2]), renames(&[(2, "h")]), rename(6, "A.PNG")] {
            let told = fx.told(fx.submit(&refused));
            assert_eq!(told["outcome"], "refused", "{asked} {refused}: {told}");
            let code = told["code"].as_str().unwrap();
            assert!(["NATIVE_PATH_PENDING", "PROJECT_BUSY"].contains(&code) || code.ends_with("CONFLICT") || code.ends_with("PRECHECK_FAILED"), "{asked} {refused}: {told}");
        }
        assert!(began.elapsed() < Duration::from_secs(10), "none of them waited");
        assert_eq!(fx.engine.status(first).unwrap().state, JobState::Running);
        drop(go);
        assert_eq!(ended(&fx.told(first)), DONE, "{asked}");
    }
}

/// Evidence of an earlier version protects its paths from a batch too, names
/// compared folded.
#[test]
fn what_evidence_protects_is_no_part_of_a_batch() {
    let fx = three();
    fx.sql(
        "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at) VALUES ('g', 20, 'convert', 'r', '2026', '2026');
         INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path, source_path, lifecycle,
             created_at, updated_at) VALUES ('e', 20, 'g', 'backup', 'kept', '.private/a', 'B.PNG', 'recovery-critical', '2026', '2026');",
    );
    let before = (fx.files(), fx.rows());
    for asked in [moves(&[1, 2], Some(ART)), copies(&[1, 2], Some(ART)), deletes(&[1, 2]), renames(&[(1, "x"), (2, "y")]), renames(&[(1, "b"), (2, "a")])] {
        assert_eq!(ended(&fx.run(&asked)), ("refused", Some("NATIVE_PATH_PENDING")), "{asked}");
    }
    assert_eq!(((fx.files(), fx.rows()), fx.operations().len()), (before, 0));
    fx.sql("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'");
    assert_eq!(ended(&fx.run(&deletes(&[1, 2]))), DONE);
}

/// A whole scan at every point of a batch takes no file of it for missing or
/// for a new one.
#[test]
fn a_scan_within_a_batch_leaves_its_assets_alone() {
    for asked in [moves(&[1, 2], Some(ART)), copies(&[1, 2], Some(ART)), deletes(&[1, 2]), renames(&[(1, "b"), (2, "a")])] {
        for point in ["rename", "moved", "aside", "copy", "discard"] {
            let fx = three();
            let scan = move |engine: &crate::jobs::Engine, composition: &Arc<Composition>, submission: u64| {
                let asked = crate::scan::Asked { project: PROJECT, log: "activity", request: None, scheduled: None };
                let work = crate::jobs::Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(composition), asked)));
                let job = engine.submit(submission, &crate::scan::grant(PROJECT), work).unwrap().id;
                let told = crate::scan::summary(crate::category::tests::terminal(engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone();
                assert_eq!((&told["outcome"], &told["added"], &told["removed"]), (&json!("completed"), &json!(0), &json!(0)), "{point}: {told}");
            };
            let (engine, composition) = (Arc::downgrade(&fx.engine), Arc::clone(&fx.composition));
            fx.once(point, move || scan(&engine.upgrade().unwrap(), &composition, 50));
            // Submissions only grow, and one may have been the scan's.
            let told = change(&fx.engine, &fx.composition, 9, &asked);
            assert_eq!(ended(&told), DONE, "{asked} {point}");
            scan(&fx.engine, &fx.composition, 60);
            let present = fx.db.number("SELECT count(*) FROM assets WHERE project_id = 20 AND is_present = 1");
            assert_eq!(present, fx.files().len() as i64, "{asked} {point}: {:?}", fx.rows());
            assert_eq!(fx.db.number("SELECT count(*) FROM assets WHERE project_id = 20 AND is_present = 0"), 0, "{asked} {point}");
        }
    }
}

/// What the job reserves covers what each of its steps holds at its largest,
/// for one file of the longest names there are as for many of short ones.
#[test]
fn what_a_batch_holds_stays_within_what_its_job_reserves() {
    use crate::allocations::measure;
    use crate::persistence::assets::{NAME_BYTES, PATH_BYTES};
    let long = format!("art/{}{}", format!("{}/", "\u{1}".repeat(249)).repeat(15), "\u{1}".repeat(NAME_BYTES));
    assert!((PATH_BYTES - 200..PATH_BYTES).contains(&long.len()));
    let short: Vec<String> = (0..3000).map(|n| format!("art/{n:04}.png")).collect();
    for (kind, paths) in [Kind::Move, Kind::Copy, Kind::Delete, Kind::Rename].into_iter().flat_map(|kind| [(kind, vec![long.clone()]), (kind, short.clone())]) {
        let mut fx = Fixture::new();
        {
            let mut conn = fx.db.conn();
            let tx = conn.transaction().unwrap();
            for (id, path) in (1001i64..).zip(&paths) {
                tx.execute("INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, is_present) VALUES (?1, 20, 3, ?2, '', ?3, 1)", rusqlite::params![id, path, crate::scan::walk::name_of(path)]).unwrap();
            }
            tx.commit().unwrap();
        }
        let count = paths.len();
        let asked = AskedBatch {
            kind,
            project: PROJECT,
            assets: (1001..=1000 + count as i64).collect(),
            into: None,
            // Each the name of the next, so that all of them go round.
            names: if kind == Kind::Rename { (0..count).map(|n| if count == 1 { "b".repeat(NAME_BYTES) } else { format!("{:04}", (n + 1) % count) }).collect() } else { Vec::new() },
            reviewed: Vec::new(),
            numbering: None,
        };
        let reserved = FIXED_BYTES + asked.held_bytes(fx.db.store.asset_batch_bytes(&asked).unwrap());
        let file = Facts { device: u64::MAX, file: u64::MAX, size: i64::MAX, modified_ns: i128::from(i64::MAX), modified_ms: 1 };
        let mut lasting = 0u64;
        let (planned, planning, kept) = measure(|| fx.db.store.plan_asset_batch(&asked).unwrap().unwrap());
        lasting += kept.unsigned_abs();
        let PlannedBatch::Batch { batch, code: None, .. } = planned else { panic!("{kind:?}: {planned:?}") };
        let files = vec![file; count];
        lasting += size_of_val(files.as_slice()) as u64;
        let steps = if kind == Kind::Rename { ordered(&batch) } else { (0..count as u32).map(|member| Step { member, leg: if kind == Kind::Move { Leg::Whole } else { Leg::Aside } }).collect() };
        lasting += (steps.capacity() * size_of::<Step>()) as u64;
        let id = OperationId::parse(&"d".repeat(32)).unwrap();
        let (_, admitting, _) = measure(|| assert!(fx.db.write(|w| w.admit_asset_batch(&id, "projects", &batch, &steps, &files)).is_ok()));
        let (_, staging, _) = measure(|| if kind == Kind::Copy { fx.db.write(|w| w.stage_asset_copies(&id, &files)) });
        let (_, registering, _) = measure(|| {
            let listed = fx.db.write(|w| w.register_asset_batch(&id, &batch, steps.len(), &files)).unwrap();
            let told = Told { operation: "copy_batch", outcome: "done", code: None, assets: listed, codes: None, numbered: None, generation: String::new(), detail: None };
            assert!(summary(&Retained(Arc::new(told))).unwrap().to_string().len() < crate::protocol::MAX_MESSAGE_BYTES);
        });
        let peak = (lasting + admitting.max(staging).max(registering)).max(planning) + (count * size_of::<i64>()) as u64 + BUFFER_BYTES as u64;
        assert!(peak < reserved, "{kind:?} of {count}: {planning} {lasting}+({admitting} {staging} {registering}): {peak} of {reserved}");
    }
}

/// The codes of as many files as there may be fit one reply, and a batch of them
/// can be reserved at all.
#[test]
fn a_batch_has_as_many_files_as_one_operation_may_affect() {
    assert_eq!(2 * MEMBERS, crate::jobs::Limits::production().affected_paths);
    let codes = base64::engine::general_purpose::STANDARD.encode(vec![255; MEMBERS]);
    let told = Told {
        operation: PLAN,
        outcome: "done",
        code: None,
        assets: Listed { count: MEMBERS as u64, ids: None },
        codes: Some((codes, vec!["CASE_ONLY_RENAME_UNSUPPORTED"; 16])),
        numbered: None,
        generation: "g".repeat(32),
        detail: None,
    };
    assert!(summary(&Retained(Arc::new(told))).unwrap().to_string().len() + 4096 < crate::protocol::MAX_MESSAGE_BYTES);
}

#[test]
fn a_specification_that_is_no_batch_does_nothing() {
    for (text, why) in [
        (json!({ "operation": "move_batch", "project": 1, "assets": [1] }), "\"category\" is missing"),
        (json!({ "operation": "move_batch", "project": 1, "assets": [], "category": null }), "\"assets\" must name"),
        (json!({ "operation": "move_batch", "project": 1, "assets": 1, "category": null }), "\"assets\" must be a list"),
        (json!({ "operation": "copy_batch", "project": 1, "assets": ["1"], "category": null }), "\"assets[]\" must be"),
        (json!({ "operation": "copy_batch", "project": 1, "assets": [1], "category": 0 }), "\"category\" must be"),
        (json!({ "operation": "delete_batch", "assets": [1] }), "\"project\" is missing"),
        (json!({ "operation": "delete_batch", "project": 1, "assets": [1, 2], "reviewed": ["a"] }), "\"reviewed\" must be a list of one"),
        (json!({ "operation": "rename_batch", "project": 1, "assets": [1] }), "\"names\" must be a list of one"),
        (json!({ "operation": "plan_rename", "project": 1, "assets": [1], "names": [1] }), "\"names[]\" must be a string"),
    ] {
        let refused = crate::assets::parse(text.to_string().as_bytes(), &crate::jobs::SpecificationAuthority::Unbound).unwrap_err();
        assert!(refused.contains(why), "{text}: {refused}");
    }
}
