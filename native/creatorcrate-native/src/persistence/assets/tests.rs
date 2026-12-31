use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::records::{NewItem, NewOperation};

const ROOT: &str = "projects";
const PROJECT: i64 = 20;

fn facts(n: u64) -> Facts {
    Facts { device: 1, file: n, size: 5, modified_ns: 1_766_000_000_123_456_789, modified_ms: 1_766_000_000_123 }
}

/// Project 20, bound to its directory, with categories 3 (`art`), 4 (`off`,
/// disabled) and assets 1 (`art/deep/a.PNG`, in 3) and 2 (`b.png`).
fn database() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (20, 'x', 'x', 'tbd', 'images', '000020-x');
             INSERT INTO project_directory_ownership (project_id, token, state) VALUES (20, 'aa00000000000000000000000000000000000000000000000000000000000000', 'bound');
             INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (3, 20, 'Art', 'art', 1, 1), (4, 20, 'Off', 'off', 2, 0);
             INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, extension, mime_type, size_bytes, source_generation, is_present)
                 VALUES (1, 20, 3, 'art/deep/a.PNG', 'deep', 'a.PNG', 'png', 'image/png', 1, 4, 1), (2, 20, NULL, 'b.png', '', 'b.png', 'png', 'image/png', 1, 1, 1);",
        )
        .unwrap();
    db
}

fn asked(asset: i64, change: Change) -> Asked {
    Asked { project: PROJECT, asset, change, reviewed: None }
}

fn name(name: &str) -> Change {
    Change::Name(name.to_owned())
}

fn planned(db: &Db, asked: &Asked) -> Result<Planned, &'static str> {
    db.store.plan_asset_change(asked).unwrap().map_err(|refusal| refusal.code)
}

fn moving(db: &Db, asked: &Asked) -> Moving {
    match planned(db, asked) {
        Ok(Planned::Moving { moving, code: None, taken: false }) => moving,
        other => panic!("{other:?}"),
    }
}

fn id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

/// The application's own validator refuses and takes the same
/// (`tests/asset-filename-validation.test.js`).
#[test]
fn a_name_is_refused_where_some_storage_could_not_have_it() {
    let long = "a".repeat(255);
    for usable in ["a", "a.png", ".hidden", "Élan 2.png", "COM", "COM0.png", "COM10", "LPTx", "console.txt", "a..b", "a\u{7f}", long.as_str()] {
        assert!(!unusable(usable), "{usable:?}");
    }
    let longer = "é".repeat(128);
    for refused in [
        "", ".", "..", "a.", "a ", "a/b", "a\\b", "C:\\a", "/a", "a\u{0}", "a\nb", "\u{1f}", "a<", "a>", "a:b", "a\"", "a|b", "a?", "a*", "con", "CON.txt",
        "nul.tar.gz", "Com1", "lpt9.png", longer.as_str(),
    ] {
        assert!(unusable(refused), "{refused:?}");
    }
}

#[test]
fn an_extension_is_kept_as_it_is_written() {
    for (current, made) in [("a.PNG", "new.PNG"), ("a.tar.gz", "new.gz"), ("README", "new"), (".hidden", "new"), ("a.", "new")] {
        assert_eq!(with_extension("new", current), made, "{current}");
    }
}

/// The values are the application's (`assetReviewToken`).
#[test]
fn a_reviewed_state_is_witnessed_as_the_application_witnesses_it() {
    let asset = |category, path: &str, generation| Asset { project: 20, category, path: path.to_owned(), filename: String::new(), generation, present: true };
    assert_eq!(review(1, &asset(Some(3), "art/Élan.png", 4)), "v1._s1pJyg6rYauSO4oS-Zsclkh8cxqTdBAytNdAtgu1Zk");
    assert_eq!(review(2, &asset(None, "a.png", 0)), "v1.CXSnp6ZLbOK0bT_Zx8l0ss1rxUE2RRPxaLQUa0xtkEo");
}

#[test]
fn a_change_is_decided_from_the_records() {
    let db = database();
    let renamed = moving(&db, &asked(1, name("New.webp")));
    assert_eq!((renamed.from.as_str(), renamed.to.as_str(), &renamed.place, renamed.was), ("art/deep/a.PNG", "art/deep/New.webp", &Place::Kept, Some(3)));
    assert_eq!(moving(&db, &asked(1, Change::Basename("New".to_owned()))).to, "art/deep/New.PNG");
    let into = moving(&db, &asked(2, Change::Into(Some(3))));
    assert_eq!((into.to.as_str(), into.place), ("art/b.png", Place::Into(Some(Category { id: 3, slug: "art".to_owned() }))));
    assert_eq!(moving(&db, &asked(1, Change::Into(Some(3)))).to, "art/a.PNG", "directly into the category it is beneath");
    assert_eq!(moving(&db, &asked(1, Change::Into(None))).to, "a.PNG");

    let basename = |text: &str| Change::Basename(text.to_owned());
    for (asset, change, code) in [
        (1, name("a.PNG"), UNCHANGED),
        (1, name("A.png"), CASE_ONLY),
        (1, basename("A"), CASE_ONLY),
        (1, basename("a"), UNCHANGED),
        (1, name("con.png"), INVALID_FILENAME),
        (1, basename(&"a".repeat(253)), INVALID_FILENAME),
        (2, name(".CreatorCrate-Owner"), INVALID_FILENAME),
        (99, name("x.png"), ASSET_NOT_FOUND),
        (90, name("x.png"), ASSET_NOT_FOUND),
        (99, basename("a/b"), ASSET_NOT_FOUND),
        (99, name("a/b"), INVALID_FILENAME),
    ] {
        assert_eq!(planned(&db, &asked(asset, change.clone())), Err(code), "{asset} {change:?}");
    }
    assert!(planned(&db, &asked(1, name(".creatorcrate-owner"))).is_ok(), "beneath the project's directory it is an ordinary name");
    for (change, refused) in [(Change::Into(Some(9)), CATEGORY_INVALID), (Change::Into(Some(4)), CATEGORY_DISABLED)] {
        assert!(matches!(planned(&db, &asked(1, change)), Ok(Planned::Refused { code, .. }) if code == refused));
    }
    assert!(matches!(planned(&db, &asked(2, Change::Into(None))), Ok(Planned::Moving { code: Some(UNCHANGED), .. })));
    db.conn().execute_batch("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (5, 20, 'art/b.png', 'b.png', 0)").unwrap();
    assert!(matches!(planned(&db, &asked(2, Change::Into(Some(3)))), Ok(Planned::Moving { taken: true, .. })), "a missing asset has its path too");

    let reviewed = |token: &str| Asked { reviewed: Some(token.to_owned()), ..asked(1, name("x.png")) };
    let current = review(1, &asset(&db.conn(), PROJECT, 1).unwrap().unwrap());
    assert_eq!(moving(&db, &reviewed(&current)).generation, Some(4));
    db.conn().execute_batch("UPDATE assets SET source_generation = 5 WHERE id = 1").unwrap();
    assert_eq!(planned(&db, &reviewed(&current)), Err(REVIEW_STALE));
    db.conn().execute_batch("UPDATE assets SET is_present = 0 WHERE id = 1").unwrap();
    assert_eq!(planned(&db, &reviewed(&current)), Err(ASSET_MISSING));
    db.conn().execute_batch("UPDATE project_directory_ownership SET state = 'pending' WHERE project_id = 20").unwrap();
    assert_eq!(planned(&db, &asked(2, name("x.png"))), Ok(Planned::Unowned { directory: true }));
    db.conn().execute_batch("UPDATE projects SET project_dir = NULL WHERE id = 20").unwrap();
    assert_eq!(planned(&db, &asked(2, name("x.png"))), Ok(Planned::Unowned { directory: false }));
    db.conn().execute_batch("UPDATE projects SET status = 'archived' WHERE id = 20").unwrap();
    assert_eq!(planned(&db, &asked(2, name("x.png"))), Err(PROJECT_ARCHIVED));
    assert_eq!(planned(&db, &Asked { project: 77, ..asked(2, name("x.png")) }), Err(PROJECT_NOT_FOUND));
}

/// What a change was decided from is decided again as it is admitted.
#[test]
fn what_changed_since_the_decision_refuses_the_change_and_records_nothing() {
    for (sql, change, code) in [
        ("UPDATE projects SET archived_at = '2026' WHERE id = 20", name("x.png"), PROJECT_ARCHIVED),
        ("UPDATE projects SET project_dir = '000020-y' WHERE id = 20", name("x.png"), BUSY),
        ("UPDATE project_directory_ownership SET state = 'pending' WHERE project_id = 20", name("x.png"), BUSY),
        ("DELETE FROM assets WHERE id = 2", name("x.png"), ASSET_NOT_FOUND),
        ("UPDATE assets SET is_present = 0 WHERE id = 2", name("x.png"), ASSET_MISSING),
        ("UPDATE assets SET relative_path = 'c.png' WHERE id = 2", name("x.png"), BUSY),
        ("INSERT INTO assets (project_id, relative_path, filename) VALUES (20, 'x.png', 'x.png')", name("x.png"), CONFLICT),
        ("UPDATE project_asset_categories SET enabled = 0 WHERE id = 3", Change::Into(Some(3)), CATEGORY_DISABLED),
        ("DELETE FROM assets WHERE id = 1; DELETE FROM project_asset_categories WHERE id = 3", Change::Into(Some(3)), CATEGORY_INVALID),
    ] {
        let mut db = database();
        let change = (moving(&db, &asked(2, change)), facts(1));
        db.conn().execute_batch(sql).unwrap();
        let admitted = db.write(|w| w.admit_asset_changes(&id(1), ROOT, std::slice::from_ref(&change)));
        assert_eq!(admitted.unwrap_err().code, code, "{sql}");
        assert_eq!(db.number("SELECT count(*) FROM native_operations"), 0, "{sql}");
    }
}

fn record(db: &mut Db, n: u8, effect: Effect, path: &str, source: Option<&str>) {
    db.write(|w| {
        w.insert_operation(&NewOperation {
            id: id(n),
            label: "archive_create".to_owned(),
            project_id: Some(PROJECT),
            root_label: ROOT.to_owned(),
            private_dir: format!("op-{n}"),
            registration_context: None,
        })?;
        w.insert_item(&id(n), &NewItem { ordinal: 0, effect, path: path.to_owned(), source_path: source.map(str::to_owned), registration_context: None })?;
        w.advance(&id(n), Phase::Preparing, Phase::Executing)?;
        w.admit_item(&id(n), 0)
    });
}

#[test]
fn a_change_is_refused_only_where_something_recorded_acts_on_one_of_its_names() {
    // `art/deep/a.PNG` becomes `art/deep/x.png`.
    for (path, source, refused) in [
        ("art/deep/a.PNG", None, true),
        ("ART/Deep/X.PNG", None, true),
        ("art", None, true),
        ("art/deep/x.png/beneath", None, true),
        ("elsewhere.zip", Some("art/deep/a.png"), true),
        ("art/deep/b.png", Some("art/a.PNG"), false),
        ("art/dee", None, false),
    ] {
        for evidence in [false, true] {
            let mut db = database();
            let change = (moving(&db, &asked(1, name("x.png"))), facts(1));
            if evidence {
                let conn = db.conn();
                conn.execute_batch(
                    "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at) VALUES ('g', 20, 'convert', 'r', '2026', '2026');",
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path,
                         source_path, destination_path, lifecycle, created_at, updated_at) VALUES ('e', 20, 'g', 'backup', 'kept', '.private/a', ?1, ?2, 'recovery-critical', '2026', '2026')",
                    params![source, path],
                )
                .unwrap();
            } else {
                record(&mut db, 9, Effect::Copy, path, source);
            }
            let admit = |db: &mut Db| db.write(|w| w.admit_asset_changes(&id(1), ROOT, std::slice::from_ref(&change))).map_err(|refusal| refusal.code);
            assert_eq!(admit(&mut db), if refused { Err(PATH_PENDING) } else { Ok(()) }, "{path} {source:?} {evidence}");
            if refused {
                // Once it protects nothing any more, nothing is in the way.
                db.conn()
                    .execute_batch("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'; UPDATE native_operation_items SET pending = 0")
                    .unwrap();
                assert_eq!(admit(&mut db), Ok(()), "{path} {evidence}");
            }
        }
    }
}

#[test]
fn a_registration_moves_the_row_and_leaves_everything_that_refers_to_it() {
    let mut db = database();
    db.conn()
        .execute_batch(
            "INSERT INTO releases (id, project_id, title) VALUES (6, 20, 'r');
             INSERT INTO release_assets (release_id, asset_id) VALUES (6, 1);
             INSERT INTO asset_tags (asset_id, tag_id) VALUES (1, 2);",
        )
        .unwrap();
    let watch = db.store.watch_holds(PROJECT, ROOT, 4096).unwrap();
    let change = (moving(&db, &asked(1, Change::Into(None))), facts(1));
    assert!(db.write(|w| w.admit_asset_changes(&id(1), ROOT, std::slice::from_ref(&change))).is_ok());
    let mut watched = Vec::new();
    assert!(watch.visit(|path| {
        watched.push(path.to_owned());
        true
    }));
    assert_eq!(watched, ["a.PNG", "art/deep/a.PNG"], "a scan under way is told of both names");
    let pending = db.store.read(|store| store.pending(Some(PROJECT), ROOT)).unwrap().unwrap();
    assert_eq!((pending.len(), pending[0].path.as_str(), pending[0].source_path.as_deref()), (1, "a.PNG", Some("art/deep/a.PNG")));

    let after = (change.0.clone(), Facts { size: 9, ..change.1 });
    let register = |db: &mut Db| db.write(|w| w.register_asset_changes(&id(1), std::slice::from_ref(&after))).unwrap().pop().unwrap();
    let told = register(&mut db);
    let expected = json!({
        "id": 1, "project_id": 20, "category_id": null, "relative_path": "a.PNG", "nested_path": "", "filename": "a.PNG", "extension": "png",
        "mime_type": "image/png", "size_bytes": 9, "modified_at": "2025-12-17T19:33:20.123Z", "source_generation": 4, "is_present": 1, "missing_since": null,
    });
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(told[field], *value, "{field}");
    }
    let text = |sql: &str| db.text(sql).unwrap();
    assert_eq!(text("SELECT phase || outcome || registration_round || (acknowledged_at IS NOT NULL) FROM native_operations"), "settledcompleted11");
    assert_eq!(text("SELECT state || pending || registered_round FROM native_operation_items"), "applied01");
    assert_eq!(
        text("SELECT reply || (r.permit_token = o.permit_token) FROM native_registration_receipts AS r JOIN native_operations AS o USING (operation_id)"),
        "{\"assets\":[1]}1"
    );
    assert_eq!(text("SELECT subsystem || event || kind || project_id || context_json FROM application_logs"), "assetsasset.movedactivity20{\"destinationCategoryId\":null}");
    assert_eq!(text("SELECT (SELECT count(*) FROM release_assets WHERE asset_id = 1) || (SELECT count(*) FROM asset_tags WHERE asset_id = 1)"), "11");
    assert!(db.store.read(|store| store.pending(Some(PROJECT), ROOT)).unwrap().unwrap().is_empty());
    // Its confirmation lost, the same commit is recognized and not repeated.
    assert_eq!(register(&mut db), told);
    assert_eq!(db.number("SELECT count(*) FROM application_logs"), 1);
    assert_eq!(db.store.asset_change_standing(&id(1), 1).unwrap(), Standing::Registered(told));
    assert_eq!(db.store.asset_change_standing(&id(2), 1).unwrap(), Standing::Unregistered);
}

#[test]
fn a_record_tells_everything_its_change_depends_on() {
    let mut db = database();
    for (n, asset, change) in [(1, 1, name("x.png")), (2, 2, Change::Into(Some(3)))] {
        let change = (moving(&db, &asked(asset, change)), facts(u64::MAX));
        assert!(db.write(|w| w.admit_asset_changes(&id(n), ROOT, std::slice::from_ref(&change))).is_ok());
        assert_eq!(db.write(|w| w.interrupted_asset_change(&id(n))), Interrupted::Change(Box::new(change.0), change.1));
    }
    db.write(|w| w.end_asset_changes(&id(1), Ending::Astray, Some("why")));
    assert_eq!(db.text("SELECT phase || (SELECT state || pending FROM native_operation_items AS i WHERE i.operation_id = o.operation_id) FROM native_operations AS o ORDER BY rowid").unwrap(), "attentionuncertain1");
    assert!(matches!(db.write(|w| w.interrupted_asset_change(&id(1))), Interrupted::Change(..)));
    for (n, ending, settled) in [(1, Ending::Undone, "compensated"), (2, Ending::Lost, "kept")] {
        db.write(|w| w.end_asset_changes(&id(n), ending, None));
        db.write(|w| w.end_asset_changes(&id(n), Ending::Astray, None));
        assert_eq!(db.text(&format!("SELECT outcome FROM native_operations WHERE operation_id = '{n:032x}'")).unwrap(), settled);
        assert_eq!(db.write(|w| w.interrupted_asset_change(&id(n))), Interrupted::Settled);
    }
    assert_eq!(db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 0);
    record(&mut db, 9, Effect::Copy, "a", None);
    assert!(matches!(db.write(|w| w.interrupted_asset_change(&id(9))), Interrupted::Unknown(_)));
    assert!(matches!(db.write(|w| w.interrupted_asset_change(&id(8))), Interrupted::Unknown(_)));
}
