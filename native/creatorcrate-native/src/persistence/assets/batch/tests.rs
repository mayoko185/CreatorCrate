use super::*;
use crate::persistence::creation::tests::Db;

const ROOT: &str = "projects";
const PROJECT: i64 = 20;

/// Project 20, bound to its directory, with category 3 (`art`) and the assets
/// `paths`, numbered from 1.
fn database(paths: &[&str]) -> Db {
    let db = Db::new();
    let conn = db.conn();
    conn.execute_batch(
        "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (20, 'x', 'x', 'tbd', 'images', '000020-x');
         INSERT INTO project_directory_ownership (project_id, token, state) VALUES (20, 'aa00000000000000000000000000000000000000000000000000000000000000', 'bound');
         INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (3, 20, 'Art', 'art', 1, 1);",
    )
    .unwrap();
    for (id, path) in (1i64..).zip(paths) {
        conn.execute("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (?1, 20, ?2, ?3, 1)", params![id, path, name_of(path)]).unwrap();
    }
    db
}

fn asked(kind: Kind, assets: &[i64], names: &[&str]) -> AskedBatch {
    let into = matches!(kind, Kind::Move | Kind::Copy).then_some(3);
    AskedBatch { kind, project: PROJECT, assets: assets.to_vec(), into, names: names.iter().map(|name| (*name).to_owned()).collect(), reviewed: Vec::new(), numbering: None }
}

fn batched(db: &Db, asked: &AskedBatch) -> Batched {
    match db.store.plan_asset_batch(asked).unwrap() {
        Ok(PlannedBatch::Batch { batch, code: None, codes }) if codes.iter().all(Option::is_none) => batch,
        other => panic!("{other:?}"),
    }
}

fn id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

fn whole(batch: &Batched) -> Vec<Step> {
    let leg = match batch.kind {
        Kind::Copy => Leg::Back,
        Kind::Delete => Leg::Aside,
        _ => Leg::Whole,
    };
    (0..batch.members.len() as u32).map(|member| Step { member, leg }).collect()
}

fn admit(db: &mut Db, n: u8, batch: &Batched) -> Decided<()> {
    let files = vec![Facts { device: 1, file: 2, size: 3, modified_ns: 4_000_000, modified_ms: 4 }; batch.members.len()];
    db.write(|w| w.admit_asset_batch(&id(n), ROOT, batch, &whole(batch), &files))
}

#[test]
fn names_are_found_by_what_they_are_beneath_and_above() {
    let db = database(&["art/deep/a.png", "Art/b.png", "c.png"]);
    let batch = batched(&db, &asked(Kind::Rename, &[1, 2, 3], &["B", "x", "Y"]));
    let touched = |held: &str| {
        let mut members = Vec::new();
        batch.touched(held, |member| members.push(member));
        members.sort_unstable();
        members.dedup();
        members
    };
    for (held, members) in [
        ("art/deep/a.png", &[0][..]),
        ("ART/DEEP/b.PNG", &[0]),
        ("art/deep", &[0]),
        ("art", &[0, 1]),
        ("art/x.png", &[1]),
        ("y.png/beneath/it", &[2]),
        ("art/dee", &[]),
        ("d.png", &[]),
    ] {
        assert_eq!(touched(held), members, "{held}");
    }
    let mut directories = Vec::new();
    batch.directories(|directory| directories.push(directory.to_owned()));
    directories.sort_unstable();
    directories.dedup();
    assert_eq!(directories, ["Art", "art/deep"]);
}

#[test]
fn a_member_waits_for_the_one_that_has_its_name() {
    let db = database(&["a.png", "b.png", "C.png", "d.png"]);
    let batch = batched(&db, &asked(Kind::Rename, &[1, 2, 3, 4], &["B", "c", "e", "x"]));
    assert_eq!((0..4).map(|member| batch.waits_for(member)).collect::<Vec<_>>(), [Some(1), Some(2), None, None]);
    let mut codes = vec![None; 4];
    batch.mark_duplicates(&mut codes);
    assert_eq!(codes, [None; 4]);
}

/// The same is decided again as a batch is admitted, and once more as it is
/// registered.
#[test]
fn what_changed_since_the_decision_refuses_all_of_the_batch() {
    for (sql, kind, code) in [
        ("UPDATE projects SET archived_at = '2026' WHERE id = 20", Kind::Move, PROJECT_ARCHIVED),
        ("DELETE FROM project_directory_ownership WHERE project_id = 20", Kind::Delete, BUSY),
        ("DELETE FROM assets WHERE id = 2", Kind::Copy, "COPY_PRECHECK_FAILED"),
        ("UPDATE assets SET is_present = 0 WHERE id = 2", Kind::Delete, "DELETE_PRECHECK_FAILED"),
        ("UPDATE assets SET relative_path = 'c.png' WHERE id = 2", Kind::Move, BUSY),
        ("UPDATE assets SET relative_path = 'c.png' WHERE id = 2", Kind::Copy, BUSY),
        ("INSERT INTO assets (project_id, relative_path, filename) VALUES (20, 'art/b.png', 'b.png')", Kind::Move, "BATCH_DESTINATION_CONFLICT"),
        ("INSERT INTO assets (project_id, relative_path, filename) VALUES (20, 'art/b.png', 'b.png')", Kind::Copy, "COPY_DESTINATION_CONFLICT"),
        ("INSERT INTO assets (project_id, relative_path, filename) VALUES (20, 'y.png', 'y.png')", Kind::Rename, CONFLICT),
        ("UPDATE project_asset_categories SET enabled = 0 WHERE id = 3", Kind::Copy, "COPY_PRECHECK_FAILED"),
        (
            "INSERT INTO releases (id, project_id, title, published_date) VALUES (6, 20, 'r', '2026-01-01'); INSERT INTO release_assets (release_id, asset_id) VALUES (6, 2)",
            Kind::Delete,
            PUBLISHED,
        ),
    ] {
        let names: &[&str] = if kind == Kind::Rename { &["x", "y"] } else { &[] };
        let mut db = database(&["a.png", "b.png"]);
        let batch = batched(&db, &asked(kind, &[1, 2], names));
        db.conn().execute_batch(sql).unwrap();
        assert_eq!(admit(&mut db, 1, &batch).unwrap_err().code, code, "{sql}");
        assert_eq!(db.number("SELECT count(*) FROM native_operations"), 0, "{sql}");

        let mut db = database(&["a.png", "b.png"]);
        let batch = batched(&db, &asked(kind, &[1, 2], names));
        assert!(admit(&mut db, 1, &batch).is_ok());
        db.conn().execute_batch(sql).unwrap();
        let rows = "SELECT group_concat(id || relative_path || is_present) FROM assets WHERE project_id = 20";
        let before = db.text(rows);
        let files = [Facts::default(); 2];
        assert_eq!(db.write(|w| w.register_asset_batch(&id(1), &batch, 2, &files)).unwrap_err().code, code, "{sql}");
        assert_eq!(db.text(rows), before, "{sql}");
        assert_eq!(db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 2, "{sql}");
    }
}

/// Everything a scan under way must leave alone is told to it.
#[test]
fn an_admitted_batch_protects_every_name_it_concerns() {
    for (kind, names) in [
        (Kind::Move, &["a.png", "art/a.png", "art/b.png", "b.png"][..]),
        (Kind::Copy, &["a.png", "art/a.png", "art/b.png", "b.png"]),
        (Kind::Delete, &[".creatorcrate-delete-00000000000000000000000000000001/0", ".creatorcrate-delete-00000000000000000000000000000001/1", "a.png", "b.png"]),
    ] {
        let mut db = database(&["a.png", "b.png"]);
        let watch = db.store.watch_holds(PROJECT, ROOT, 4096).unwrap();
        let batch = batched(&db, &asked(kind, &[1, 2], &[]));
        assert!(admit(&mut db, 1, &batch).is_ok());
        let mut watched = Vec::new();
        assert!(watch.visit(|path| {
            watched.push(path.to_owned());
            true
        }));
        watched.sort_unstable();
        assert_eq!(watched, names, "{kind:?}");
        // Another batch that has one of them is refused; one beside it is not.
        let other = batched(&db, &asked(Kind::Delete, &[2], &[]));
        assert_eq!(admit(&mut db, 2, &other).unwrap_err().code, PATH_PENDING, "{kind:?}");
        db.conn().execute_batch("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (9, 20, 'z.png', 'z.png', 1)").unwrap();
        let beside = batched(&db, &asked(Kind::Delete, &[9], &[]));
        assert!(admit(&mut db, 3, &beside).is_ok(), "{kind:?}");
    }
}

/// Its confirmation lost, a commit is recognized: nothing is made twice.
#[test]
fn a_registration_is_made_once_and_tells_the_same_again() {
    let mut db = database(&["a.png", "b.png"]);
    let batch = batched(&db, &asked(Kind::Copy, &[1, 2], &[]));
    assert!(admit(&mut db, 1, &batch).is_ok() && admit(&mut db, 1, &batch).is_ok());
    let files = [Facts { size: 5, modified_ms: 1_766_000_000_123, ..Facts::default() }; 2];
    db.write(|w| w.stage_asset_copies(&id(1), &files));
    db.write(|w| w.stage_asset_copies(&id(1), &files));
    assert_eq!(db.store.asset_batch_registered(&id(1)).unwrap(), None);
    let register = |db: &mut Db| db.write(|w| w.register_asset_batch(&id(1), &batch, 2, &files)).unwrap();
    let told = register(&mut db);
    assert_eq!((told.count, told.ids.is_some()), (2, true));
    assert_eq!(register(&mut db), told);
    assert_eq!(db.store.asset_batch_registered(&id(1)).unwrap(), Some(told));
    assert_eq!(db.number("SELECT count(*) FROM assets WHERE project_id = 20"), 4);
    assert_eq!(db.text("SELECT modified_at FROM assets WHERE relative_path = 'art/b.png'").unwrap(), "2025-12-17T19:33:20.123Z");
    assert_eq!(db.number("SELECT count(*) FROM application_logs"), 1);
    assert_eq!(db.text("SELECT phase || outcome || (acknowledged_at IS NOT NULL) FROM native_operations").unwrap(), "settledcompleted1");
    assert_eq!(db.text("SELECT group_concat(state || pending || registered_round) FROM native_operation_items").unwrap(), "applied01,applied01");
    // One that has ended is not ended again.
    db.write(|w| w.end_asset_steps(&id(1), &[(0, Ending::Astray)], None));
    assert_eq!(db.write(|w| w.end_asset_batch(&id(1), false)), Some(COMPLETED));
    assert_eq!(db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 0);
}

#[test]
fn a_registered_deletion_is_open_until_its_files_are_gone() {
    let mut db = database(&["a.png", "b.png"]);
    let batch = batched(&db, &asked(Kind::Delete, &[2, 1], &[]));
    assert!(admit(&mut db, 1, &batch).is_ok());
    assert!(db.write(|w| w.register_asset_batch(&id(1), &batch, 2, &[Facts::default(); 2])).is_ok());
    assert_eq!(db.number("SELECT count(*) FROM assets WHERE project_id = 20"), 0);
    assert_eq!(db.text("SELECT phase FROM native_operations").unwrap(), "cleanup");
    assert_eq!(db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 0, "its names are free");
    assert!(matches!(db.write(|w| w.interrupted_asset_change(&id(1))), super::super::Interrupted::Batch(batch) if batch.registered && batch.kind == Kind::Delete));
    let left = db.write(|w| w.unreturned_asset_files(&id(1), true, None));
    assert_eq!(left.iter().map(|file| (file.ordinal, file.from.as_str())).collect::<Vec<_>>(), [(0, "b.png"), (1, "a.png")]);
    assert_eq!(db.write(|w| w.unreturned_asset_files(&id(1), true, Some(0))).len(), 1);
    assert_eq!(db.write(|w| w.end_asset_batch(&id(1), true)), None);
    assert_eq!(db.write(|w| w.end_asset_batch(&id(1), false)), Some(COMPLETED));
}
