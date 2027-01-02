use super::super::tests::{ROOT, acquire, database, directory, parsed, protect, publication, rows};
use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::settings::REBUILD_KEY;

fn meta(db: &Db, key: &str) -> Option<Value> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'")).map(|text| serde_json::from_str(&text).unwrap())
}

fn lifecycle(db: &Db) -> Value {
    meta(db, PUBLICATION_LIFECYCLE_KEY).expect("a record")
}

fn store(db: &Db, key: &str, value: &str) {
    db.conn().execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [key, value]).unwrap();
}

/// The images 90, 91 and 92 of project 9, which has a directory.
fn images() -> Db {
    let db = database();
    db.conn().execute_batch("UPDATE projects SET project_dir = 'q' WHERE id = 9; UPDATE assets SET mime_type = 'image/png' WHERE project_id = 9").unwrap();
    db
}

/// The same, with a complete index.
fn complete() -> Db {
    let mut db = images();
    db.write(|w| w.initialize_lifecycle());
    for asset in [90, 91, 92] {
        db.write(|w| w.import_step(asset, Err(GONE), ROOT)).unwrap();
    }
    assert_eq!(lifecycle(&db)["phase"], "completed");
    db
}

fn of(asset: i64) -> Publication {
    parsed(&publication(asset, &directory("aaaaaaaa"))).unwrap()
}

#[test]
fn a_record_is_trusted_whole_or_not_at_all() {
    let whole: Value = serde_json::from_str(&Lifecycle::regeneration(Mode::Restore).json("2027-01-01T00:00:00.000Z")).unwrap();
    assert_eq!(Lifecycle::parse(&whole.to_string()), Some(Lifecycle::regeneration(Mode::Restore)));
    let names: Vec<&String> = whole["counts"].as_object().unwrap().keys().collect();
    assert_eq!(names.len(), 11);
    for (member, value) in [
        ("version", json!(2)), ("mode", json!("import")), ("mode", json!("upgrade ")), ("phase", json!("paused")), ("phase", json!("running")), ("cursor", json!(1)),
        ("cursor", json!(-1)), ("cursor", json!("0")), ("upperBound", json!(1.5)), ("repairRequired", json!(1)), ("counts", json!({})), ("counts", json!([])),
    ] {
        let mut record = whole.clone();
        record[member] = value.clone();
        assert_eq!(Lifecycle::parse(&record.to_string()), None, "{member}: {value}");
        record.as_object_mut().unwrap().remove(member);
        assert_eq!(Lifecycle::parse(&record.to_string()), None, "without {member}");
    }
    for text in ["", "null", "[]", "{", "{} {}"] {
        assert_eq!(Lifecycle::parse(text), None, "{text}");
    }
    let mut running = whole;
    (running["mode"], running["phase"], running["upperBound"]) = (json!("upgrade"), json!("running"), json!(7));
    assert!(Lifecycle::parse(&running.to_string()).unwrap().importing());
}

#[test]
fn the_first_start_begins_the_import_and_a_later_one_goes_on_with_it() {
    let mut db = images();
    // Neither an absent image nor an archived or directory-less project is left out.
    db.conn().execute_batch("UPDATE assets SET is_present = 0 WHERE id = 92; UPDATE projects SET status = 'archived', project_dir = NULL WHERE id = 9").unwrap();
    assert_eq!(db.store.publication_lifecycle().unwrap(), Ok(None));
    let text = db.write(|w| w.initialize_lifecycle());
    let record = lifecycle(&db);
    assert_eq!(db.store.publication_lifecycle().unwrap(), Ok(Some(text.clone())));
    assert_eq!((&record["mode"], &record["phase"], &record["upperBound"], &record["repairRequired"]), (&json!("upgrade"), &json!("running"), &json!(92), &json!(false)));
    let at = record["updatedAt"].as_str().unwrap();
    assert!(at.len() == 24 && at.ends_with('Z') && at.as_bytes()[10] == b'T', "{at}");
    let page = |cursor, upper| db.store.import_page(cursor, upper).unwrap().iter().map(|image| image["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!((page(0, 92), page(90, 91), page(92, 92)), (vec![90, 91, 92], vec![91], vec![]));
    assert_eq!(db.write(|w| w.initialize_lifecycle()), text, "what there is stays");

    for broken in ["", "nothing", r#"{"version":1,"mode":"upgrade"}"#, &"x".repeat(20_000)] {
        store(&db, PUBLICATION_LIFECYCLE_KEY, broken);
        assert_eq!(db.store.publication_lifecycle().unwrap(), Err(()));
        assert!(db.store.write(|w| w.require_publication_repair()).is_err(), "no step is made on its word");
        db.write(|w| w.initialize_lifecycle());
        let record = lifecycle(&db);
        assert_eq!((&record["mode"], &record["phase"], &record["repairRequired"]), (&json!("reset"), &json!("completed"), &json!(true)), "{broken:.9}");
    }
    db.conn().execute("UPDATE app_meta SET value = x'00' WHERE key = ?1", [PUBLICATION_LIFECYCLE_KEY]).unwrap();
    assert_eq!(db.store.publication_lifecycle().unwrap(), Err(()));
}

#[test]
fn a_page_of_the_import_is_bounded() {
    let db = images();
    for asset in 1_000..1_000 + IMPORT_PAGE {
        db.conn()
            .execute(
                "INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present)
                 VALUES (?1, 9, 'x/' || ?1, 'x', 'PNG', 'image/PNG', 1, '2026-01-01', 1)",
                [asset],
            )
            .unwrap();
    }
    let first = db.store.import_page(0, 9_999).unwrap();
    assert_eq!(first.len() as i64, IMPORT_PAGE);
    let rest = db.store.import_page(first.last().unwrap()["id"].as_i64().unwrap(), 9_999).unwrap();
    assert_eq!((rest.len(), rest.last().unwrap()["id"].as_i64()), (3, Some(1_000 + IMPORT_PAGE - 1)));
}

/// A publication and the step that says so are there together or not at all.
#[test]
fn a_step_of_the_import_installs_and_advances_at_once() {
    let mut db = images();
    assert_eq!(db.write(|w| w.import_step(90, Ok(&of(90)), ROOT)), None, "nothing is imported before it began");
    db.write(|w| w.initialize_lifecycle());
    // The record cannot be written: the publication is not there either.
    db.conn().execute_batch("CREATE TRIGGER fails BEFORE UPDATE ON app_meta BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    assert!(db.store.write(|w| w.import_step(90, Ok(&of(90)), ROOT)).is_err());
    assert_eq!((rows(&db), &lifecycle(&db)["cursor"]), ((0, 0, 0), &json!(0)));
    db.conn().execute_batch("DROP TRIGGER fails").unwrap();

    let (text, decided) = db.write(|w| w.import_step(90, Ok(&of(90)), ROOT)).unwrap();
    assert_eq!((decided, serde_json::from_str::<Value>(&text).unwrap()), (IMPORTED, lifecycle(&db)));
    assert_eq!((rows(&db), &lifecycle(&db)["cursor"]), ((1, 2, 0), &json!(90)));
    assert_eq!(db.write(|w| w.import_step(90, Err("missing"), ROOT)), None, "an image is decided once");
    assert_eq!(db.write(|w| w.import_step(93, Err("missing"), ROOT)), None, "nothing beyond the last one");
    assert_eq!(lifecycle(&db)["repairRequired"], false);
    assert!(db.write(|w| w.import_step(92, Err("missing"), ROOT)).is_some());
    let record = lifecycle(&db);
    assert_eq!((&record["phase"], &record["cursor"], &record["repairRequired"]), (&json!("completed"), &json!(92), &json!(true)));
    assert_eq!((&record["counts"]["imported"], &record["counts"]["missing"]), (&json!(1), &json!(1)));
    assert_eq!(db.write(|w| w.import_step(92, Err("missing"), ROOT)), None, "it is over");
}

#[test]
fn what_the_index_says_decides_a_found_publication() {
    let mut db = images();
    db.conn().execute("INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES (95, 9, 'z.png', 'z', 'png', 'image/png', 1, '2026-01-01', 1)", []).unwrap();
    db.write(|w| w.initialize_lifecycle());
    db.write(|w| w.install_publication(&of(90), ROOT)).unwrap();
    acquire(&mut db, 91, &directory("bbbbbbbb"), "one").unwrap().unwrap();
    // A file in the middle of a move tells nothing of what was made from it.
    protect(&db.conn(), 9, ROOT, "ART2", None);
    db.conn().execute("DELETE FROM assets WHERE id = 95", []).unwrap();
    let mut decided = |asset| db.write(|w| w.import_step(asset, Ok(&of(asset)), ROOT)).unwrap().1;
    assert_eq!([decided(90), decided(91), decided(92), decided(95)], [ALREADY_PUBLISHED, RECOVERY_PENDING, STALE, GONE]);
    assert_eq!((rows(&db), &lifecycle(&db)["repairRequired"]), ((1, 2, 1), &json!(true)), "only what was stale needs a repair");
}

#[test]
fn the_import_ends_when_no_image_is_left_to_it() {
    let mut db = images();
    assert_eq!(db.write(|w| w.complete_import()), None);
    let begun = db.write(|w| w.initialize_lifecycle());
    assert_eq!(db.write(|w| w.complete_import()), Some(begun), "not while there are images");
    db.conn().execute("DELETE FROM assets WHERE id > 90", []).unwrap();
    db.write(|w| w.import_step(90, Err(GONE), ROOT)).unwrap();
    assert_eq!(lifecycle(&db)["phase"], "running");
    let ended = db.write(|w| w.complete_import()).unwrap();
    assert_eq!((&lifecycle(&db)["phase"], &lifecycle(&db)["cursor"]), (&json!("completed"), &json!(92)));
    assert_eq!(db.write(|w| w.complete_import()), Some(ended));
    // An installation without an image has nothing to import.
    let mut empty = Db::new();
    empty.conn().execute("DELETE FROM assets", []).unwrap();
    empty.write(|w| w.initialize_lifecycle());
    empty.write(|w| w.complete_import()).unwrap();
    assert_eq!(lifecycle(&empty)["phase"], "completed");
}

/// The candidate and the need its end gives rise to change together.
#[test]
fn a_candidate_is_given_up_with_its_repair_need_or_not_at_all() {
    let mut db = complete();
    acquire(&mut db, 90, &directory("aaaaaaaa"), "one").unwrap().unwrap();
    let abandon = |db: &mut Db, id: &str, source| db.write(|w| w.abandon_publication_intent((9, 90, id), source, ROOT));
    assert_eq!(abandon(&mut db, "two", None), Ok(false));
    assert_eq!(db.write(|w| w.abandon_publication_intent((7, 90, "one"), None, ROOT)), Ok(false));
    for path in ["A.PNG", "a.png/part"] {
        protect(&db.conn(), 9, ROOT, path, None);
        assert_eq!(abandon(&mut db, "one", Some("a.png")).unwrap_err().code, "NATIVE_PATH_PENDING", "{path}");
        assert_eq!(abandon(&mut db, "two", Some("a.png")), Ok(false), "another's candidate is not kept back");
    }
    assert_eq!((rows(&db), &lifecycle(&db)["repairRequired"]), ((0, 0, 1), &json!(false)), "nothing was written");

    db.conn().execute_batch("CREATE TRIGGER fails BEFORE DELETE ON generated_image_publication_intents BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    assert!(db.store.write(|w| w.abandon_publication_intent((9, 90, "one"), None, ROOT)).is_err());
    assert_eq!((rows(&db), &lifecycle(&db)["repairRequired"]), ((0, 0, 1), &json!(false)));
    db.conn().execute_batch("DROP TRIGGER fails; CREATE TRIGGER fails BEFORE UPDATE ON app_meta BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    assert!(db.store.write(|w| w.abandon_publication_intent((9, 90, "one"), None, ROOT)).is_err());
    assert_eq!(rows(&db), (0, 0, 1), "no candidate goes without its need");
    db.conn().execute_batch("DROP TRIGGER fails").unwrap();

    // Without a source to ask about, as for one whose files are damaged.
    assert_eq!(abandon(&mut db, "one", None), Ok(true));
    assert_eq!((rows(&db), &lifecycle(&db)["repairRequired"]), ((0, 0, 0), &json!(true)));
}

/// A need is answered with its rebuild, or stays.
#[test]
fn a_repair_need_is_settled_with_the_rebuild_that_answers_it() {
    let mut db = images();
    db.write(|w| w.initialize_lifecycle());
    assert!(db.write(|w| w.require_publication_repair()));
    assert_eq!(db.write(|w| w.admit_publication_repair()), None, "not before the index is complete");
    let mut db = complete();
    assert_eq!(db.write(|w| w.admit_publication_repair()), None, "nothing is needed");
    db.write(|w| w.require_publication_repair());
    db.conn().execute_batch("CREATE TRIGGER fails BEFORE INSERT ON app_meta WHEN NEW.key = 'images.publication_lifecycle.v1' BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    assert!(db.store.write(|w| w.admit_publication_repair()).is_err());
    assert_eq!((meta(&db, REBUILD_KEY), &lifecycle(&db)["repairRequired"]), (None, &json!(true)), "neither without the other");
    db.conn().execute_batch("DROP TRIGGER fails").unwrap();

    assert_eq!(db.write(|w| w.admit_publication_repair()), Some(Admission::Queued));
    let queued = meta(&db, REBUILD_KEY).unwrap();
    assert_eq!((&queued["reason"], &queued["mode"], &queued["phase"], &queued["reconcileAll"]), (&json!("publication-repair"), &json!("automatic"), &json!("queued"), &json!(true)));
    assert_eq!((&queued["previousPolicy"], &queued["total"]), (&queued["targetPolicy"], &json!(3)));
    assert_eq!(lifecycle(&db)["repairRequired"], false);

    let need = |db: &mut Db| {
        db.write(|w| w.require_publication_repair());
        db.write(|w| w.admit_publication_repair())
    };
    assert_eq!(need(&mut db), Some(Admission::Covered), "it is still to start");
    assert_eq!(meta(&db, REBUILD_KEY).unwrap(), queued);
    db.write(|w| w.claim_rebuild(queued["runId"].as_str().unwrap()));
    assert_eq!(need(&mut db), Some(Admission::Queued), "one that started may be past the image");
    assert_ne!(meta(&db, REBUILD_KEY).unwrap()["runId"], queued["runId"]);

    db.write(|w| w.queue_rebuild()).unwrap();
    let manual = meta(&db, REBUILD_KEY).unwrap();
    assert_eq!(need(&mut db), Some(Admission::Covered), "a rebuild of everything a user asked for");
    assert_eq!(lifecycle(&db)["repairRequired"], false);
    db.write(|w| w.claim_rebuild(manual["runId"].as_str().unwrap()));
    assert_eq!(need(&mut db), Some(Admission::Deferred), "which is never cut short");
    assert_eq!((&lifecycle(&db)["repairRequired"], &meta(&db, REBUILD_KEY).unwrap()["runId"]), (&json!(true), &manual["runId"]));
    db.write(|w| w.finish_rebuild(manual["runId"].as_str().unwrap()));
    assert_eq!(db.write(|w| w.admit_publication_repair()), Some(Admission::Queued), "once it ended");
    assert_eq!(lifecycle(&db)["repairRequired"], false);
    // What is no record covers nothing.
    store(&db, REBUILD_KEY, "{}");
    assert_eq!(need(&mut db), Some(Admission::Queued));
}
