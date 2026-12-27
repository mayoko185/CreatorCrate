use super::*;
use crate::persistence::creation::tests::Db;
use crate::reads::snapshot::Item;

fn tagged(db: &Db, table: &str) -> Vec<(i64, i64)> {
    let conn = db.conn();
    let mut statement = conn.prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2")).unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

/// The records a read writes, as JSON lines.
fn read(db: &Db, body: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<String> {
    let stopping = std::sync::atomic::AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    body(&db.store, &mut out).unwrap();
    String::from_utf8(out.into_bytes()).unwrap().lines().map(str::to_owned).collect()
}

#[test]
fn a_tag_is_named_once_whatever_its_case() {
    let mut db = Db::new();
    let long = "é".repeat(101);
    for (name, code, message) in [
        ("  ", TAG_INVALID, "Tag name is required."),
        (long.as_str(), TAG_INVALID, "Tag name must be 100 characters or fewer."),
        (" ALPHA ", TAG_NAME_TAKEN, "A tag with this name already exists."),
    ] {
        let refusal = db.write(|w| w.create_tag(name)).unwrap_err();
        assert_eq!((refusal.code, refusal.fields[0].field, refusal.fields[0].message.as_str()), (code, "name", message));
        assert_eq!(db.write(|w| w.rename_tag(2, name)).unwrap_err().code, code);
    }
    let created = db.write(|w| w.create_tag("\u{feff}ÀΣ ")).unwrap();
    assert_eq!((created.display_name.as_str(), created.normalized_name.as_str()), ("ÀΣ", "àς"));

    let (renamed, changed) = db.write(|w| w.rename_tag(1, "alpha")).unwrap();
    assert_eq!((renamed.display_name.as_str(), changed), ("alpha", true), "its own name is not taken by itself");
    assert!(!db.write(|w| w.rename_tag(1, " alpha ")).unwrap().1);
    assert_eq!(db.write(|w| w.rename_tag(99, "New")).unwrap_err().code, TAG_NOT_FOUND);
}

#[test]
fn a_tag_that_must_exist_is_created_at_most_once() {
    let mut db = Db::new();
    let (first, created) = db.write(|w| w.ensure_tag("NSFW")).unwrap();
    assert_eq!((first.normalized_name.as_str(), created), ("nsfw", true));
    assert_eq!(db.write(|w| w.ensure_tag("NSFW")).unwrap(), (first, false));
    // A row written before names were trimmed is the same tag.
    db.conn().execute("INSERT INTO tags (id, display_name, normalized_name) VALUES (70, ' Old ', ' old ')", []).unwrap();
    assert_eq!(db.write(|w| w.ensure_tag("OLD")).unwrap().0.id, 70);
}

#[test]
fn deleting_a_tag_takes_its_uses_with_it() {
    let mut db = Db::new();
    db.write(|w| w.replace_project_tags(7, &[1, 2])).unwrap();
    db.write(|w| w.replace_asset_tags(9, 90, &[1], &review(9, 90, &[]))).unwrap();
    assert_eq!(db.write(|w| w.delete_tag(1)), Ok(()));
    assert_eq!((tagged(&db, "project_tags"), tagged(&db, "asset_tags")), (vec![(7, 2)], vec![]));
    assert_eq!(db.write(|w| w.delete_tag(1)).unwrap_err().code, TAG_NOT_FOUND);
}

#[test]
fn a_projects_tags_become_exactly_those_named() {
    let mut db = Db::new();
    let replace = |db: &mut Db, project, tags: &[i64]| db.write(|w| w.replace_project_tags(project, tags));
    assert_eq!(replace(&mut db, 7, &[3, 1]), Ok(Replaced { project: 7, assigned: 2, removed: 0 }));
    db.conn().execute("UPDATE project_tags SET created_at = 'kept' WHERE tag_id = 1", []).unwrap();
    assert_eq!(replace(&mut db, 7, &[2, 1]), Ok(Replaced { project: 7, assigned: 1, removed: 1 }));
    assert_eq!(db.text("SELECT created_at FROM project_tags WHERE tag_id = 1").as_deref(), Some("kept"));
    // One missing tag refuses the whole set.
    assert_eq!(replace(&mut db, 7, &[1, 99]).unwrap_err().code, TAG_NOT_FOUND);
    assert_eq!(tagged(&db, "project_tags"), [(7, 1), (7, 2)]);
    assert_eq!(replace(&mut db, 8, &[1]).unwrap_err().code, PROJECT_ARCHIVED);
    assert_eq!(replace(&mut db, 99, &[1]).unwrap_err().code, PROJECT_NOT_FOUND);
    assert_eq!(replace(&mut db, 7, &[]), Ok(Replaced { project: 7, assigned: 0, removed: 2 }));
}

#[test]
fn an_assets_tags_are_replaced_only_as_they_were_reviewed() {
    let mut db = Db::new();
    // The application's own witness of project 9, asset 90 and tags 1 and 3.
    assert_eq!(review(9, 90, &[1, 3]), "t1.6mOtEvG_dW2j_Y1AFtdP04MWxvJhNaE9jvfSieBlUos");
    assert_eq!(review(9, 90, &[]), "t1.TxOfoFvCpS1nVXNXr5PU_XYvg_6dXrJjqBzIpFe_kiw");
    let replace = |db: &mut Db, project, asset, tags: &[i64], reviewed: &str| {
        db.write(|w| w.replace_asset_tags(project, asset, tags, reviewed))
    };
    let none = review(9, 90, &[]);
    assert_eq!(replace(&mut db, 9, 90, &[3, 1], &none), Ok(Replaced { project: 9, assigned: 2, removed: 0 }));
    // The same save again was reviewed against a set that is gone.
    assert_eq!(replace(&mut db, 9, 90, &[2], &none).unwrap_err().code, TAG_SET_STALE);
    assert_eq!(replace(&mut db, 9, 90, &[2], "t1.forged").unwrap_err().code, TAG_SET_STALE);
    assert_eq!(tagged(&db, "asset_tags"), [(90, 1), (90, 3)]);
    let reviewed = review(9, 90, &[1, 3]);
    assert_eq!(replace(&mut db, 7, 90, &[2], &reviewed).unwrap_err().code, ASSET_NOT_FOUND, "another project's asset");
    assert_eq!(replace(&mut db, 9, 90, &[99], &reviewed).unwrap_err().code, TAG_NOT_FOUND);
    assert_eq!(replace(&mut db, 9, 90, &[], &reviewed), Ok(Replaced { project: 9, assigned: 0, removed: 2 }));
    db.conn().execute("UPDATE projects SET status = 'archived' WHERE id = 9", []).unwrap();
    assert_eq!(replace(&mut db, 9, 90, &[1], &none).unwrap_err().code, PROJECT_ARCHIVED);
}

/// The fixture's projects have no directory at all.
#[test]
fn a_project_is_archived_once_without_its_directory() {
    let mut db = Db::new();
    let archived = db.write(|w| w.archive_project(7)).unwrap();
    assert_eq!((archived.id, archived.status.as_str(), archived.project_type.as_str()), (7, "archived", "images"));
    assert_eq!(db.text("SELECT archived_at FROM projects WHERE id = 7"), Some(archived.archived_at));
    for closed in [7, 8] {
        assert_eq!(db.write(|w| w.archive_project(closed)).unwrap_err().code, PROJECT_ARCHIVED);
    }
    assert_eq!(db.write(|w| w.archive_project(99)).unwrap_err().code, PROJECT_NOT_FOUND);
    assert_eq!(db.number("SELECT COUNT(*) FROM projects WHERE status = 'archived'"), 2);
}

#[test]
fn the_reads_tell_tags_in_the_catalogues_order_and_who_has_them() {
    let mut db = Db::new();
    db.write(|w| w.replace_project_tags(7, &[3, 2, 1])).unwrap();
    db.write(|w| w.replace_asset_tags(9, 90, &[2], &review(9, 90, &[]))).unwrap();
    let all = [r#"[5,1,"Alpha","alpha"]"#, r#"[5,2,"beta","beta"]"#, r#"[5,3,"Gamma","gamma"]"#];
    assert_eq!(read(&db, |store, out| store.browse_tags(out, None)), all);
    assert_eq!(read(&db, |store, out| store.browse_tags(out, Some(2))), all[1..2]);
    assert!(read(&db, |store, out| store.browse_tags(out, Some(99))).is_empty());
    let project = [r#"[30,7]"#, r#"[31,7,1,"Alpha","alpha"]"#, r#"[31,7,2,"beta","beta"]"#, r#"[31,7,3,"Gamma","gamma"]"#];
    assert_eq!(read(&db, |store, out| store.browse_project_tags(out, 7)), project);
    assert!(read(&db, |store, out| store.browse_project_tags(out, 99)).is_empty());
    let asset = [r#"[30,90]"#, r#"[32,90,2,"beta","beta"]"#];
    assert_eq!(read(&db, |store, out| store.browse_asset_tags(out, 90)), asset);
    let both = read(&db, |store, out| store.browse_assigned_tags(out, &[9, 7], &[90]));
    assert_eq!(both, [&project[1..], &asset[1..]].concat());
    // A record is written the same way whatever holds it.
    let stopping = std::sync::atomic::AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    out.record(tag::SUBJECT, &[Item::Int(7)]).unwrap();
    assert_eq!(out.into_bytes(), b"[30,7]\n");
}
