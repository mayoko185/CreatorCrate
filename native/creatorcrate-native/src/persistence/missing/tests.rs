use rusqlite::{Connection, params};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::records::{Effect, ItemOutcome, ItemState, NewItem, NewOperation, OperationId, Phase};

const ROOT: &str = "projects";

/// Adds an asset of `project`, which went missing at `missing` if it did.
fn asset(conn: &Connection, id: i64, project: i64, path: &str, missing: Option<&str>) {
    conn.execute(
        "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, is_present, missing_since)
         VALUES (?1, ?2, ?3, ?3, 'png', 1, ?4, ?5)",
        params![id, project, path, missing.is_none(), missing],
    )
    .unwrap();
}

const AT: Option<&str> = Some("2026-01-02 00:00:00");

/// Records item 0 of operation `n` at `path`, admitted.
fn hold(db: &mut Db, n: u32, project: i64, root: &str, path: &str, source: Option<&str>) -> OperationId {
    let id = OperationId::parse(&format!("{n:032x}")).unwrap();
    db.write(|w| {
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "test".to_owned(),
            project_id: Some(project),
            root_label: root.to_owned(),
            private_dir: format!("d{n}"),
            registration_context: None,
        })?;
        w.advance(&id, Phase::Preparing, Phase::Executing)?;
        w.insert_item(
            &id,
            &NewItem {
                ordinal: 0,
                effect: if source.is_some() { Effect::Move } else { Effect::Capture },
                path: path.to_owned(),
                source_path: source.map(str::to_owned),
                registration_context: None,
            },
        )?;
        w.admit_item(&id, 0)
    });
    id
}

/// Records evidence `id` of an outgoing writer in `project`, naming the paths
/// of its artifact, source and destination.
fn evidence(conn: &Connection, id: &str, project: i64, lifecycle: &str, [artifact, source, destination]: [Option<&str>; 3]) {
    conn.execute(
        "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
         VALUES (?1, ?2, 'watermark', 'run', 'replace', 'now', 'now', 'now')",
        params![id, project],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason,
             artifact_path, source_path, destination_path, lifecycle, created_at, updated_at)
         VALUES (?1, ?2, ?1, 'staged-original', 'pending', ?3, ?4, ?5, ?6, 'now', 'now')",
        params![id, project, artifact.unwrap_or(".private/artifact"), source, destination, lifecycle],
    )
    .unwrap();
}

fn ids(listed: &Listed) -> Vec<i64> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(listed.ids.as_ref().expect("listed")).unwrap();
    let (mut ids, mut last, mut bytes) = (Vec::new(), 0i64, bytes.into_iter());
    while let Some(mut byte) = bytes.next() {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
            byte = bytes.next().expect("an id ends");
        }
        last += (value >> 1) as i64 ^ -((value & 1) as i64);
        ids.push(last);
    }
    assert_eq!(ids.len() as u64, listed.count);
    ids
}

fn remove(db: &mut Db, project: i64) -> Decided<Removed> {
    let measured = db.write(|w| w.missing_bytes(project, ROOT));
    match db.write(|w| w.remove_missing(project, ROOT, measured)) {
        Attempt::Decided(decided) => decided,
        Attempt::Outgrown => panic!("within what was measured"),
    }
}

fn removed(db: &mut Db, project: i64) -> (Vec<i64>, Vec<i64>) {
    let done = remove(db, project).unwrap();
    (ids(&done.removed), ids(&done.published))
}

fn left(db: &Db) -> String {
    db.text("SELECT group_concat(id) FROM (SELECT id FROM assets ORDER BY id)").unwrap_or_default()
}

#[test]
fn only_the_projects_own_missing_and_unpublished_records_are_removed() {
    let mut db = Db::new();
    let conn = db.conn();
    for (id, project, path, missing) in [
        (10, 7, "present.png", None), (11, 7, "older.png", Some("2026-01-01 00:00:00")), (12, 7, "b.png", AT), (13, 7, "a.png", AT),
        (14, 7, "published.png", AT), (15, 7, "planned.png", AT), (16, 9, "other.png", AT), (17, 8, "archived.png", AT),
    ] {
        asset(&conn, id, project, path, missing);
    }
    conn.execute_batch(
        "INSERT INTO releases (id, project_id, title, published_date) VALUES (1, 7, 'out', '2026-01-01'), (2, 7, 'planned', NULL);
         INSERT INTO release_assets (release_id, asset_id) VALUES (1, 14), (2, 14), (2, 15), (2, 10);
         INSERT INTO asset_tags (asset_id, tag_id) VALUES (15, 1), (10, 1);
         INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (7, 12, 'manual');
         INSERT INTO books (id, title, sort_order) VALUES (1, 'b', 0);
         INSERT INTO notes (id, book_id, title, sort_order) VALUES (1, 1, 'n', 0);
         INSERT INTO note_assets (note_id, asset_id) VALUES (1, 13), (1, 10);",
    )
    .unwrap();

    // The latest to go missing first, and of one moment the latest recorded.
    assert_eq!(removed(&mut db, 7), (vec![15, 13, 12, 11], vec![14]));
    assert_eq!(left(&db), "10,14,16,17,90");
    for (what, sql, value) in [
        ("releases", "SELECT group_concat(release_id || '-' || asset_id) FROM (SELECT * FROM release_assets ORDER BY 1, 2)", Some("1-14,2-10,2-14")),
        ("tags", "SELECT group_concat(asset_id) FROM asset_tags", Some("10")),
        ("primary image", "SELECT asset_id || '' FROM project_primary_images", None),
        ("notes", "SELECT group_concat(asset_id) FROM note_assets", Some("10")),
        ("kept", "SELECT (SELECT count(*) FROM releases) || (SELECT count(*) FROM notes) || (SELECT count(*) FROM tags)", Some("213")),
    ] {
        assert_eq!(db.text(sql).as_deref(), value, "{what}");
    }
    // Again there is only what the published release keeps, then nothing.
    assert_eq!(removed(&mut db, 7), (vec![], vec![14]));
    conn.execute("UPDATE releases SET published_date = NULL", []).unwrap();
    assert_eq!(removed(&mut db, 7), (vec![14], vec![]));
    let nothing = remove(&mut db, 7).unwrap();
    assert_eq!(nothing, Removed { removed: Listed { count: 0, ids: Some(String::new()) }, published: Listed { count: 0, ids: Some(String::new()) } });
}

#[test]
fn a_project_that_is_gone_or_archived_is_refused() {
    let mut db = Db::new();
    asset(&db.conn(), 17, 8, "archived.png", AT);
    for (project, refusal) in [(6, "project_not_found"), (8, "project_archived")] {
        assert_eq!(remove(&mut db, project).unwrap_err().code, refusal);
    }
    assert_eq!(left(&db), "17,90");
}

/// A protected record is no candidate, whichever way its path and the
/// protected one relate, however they are spelled and whichever end of a
/// movement it is; a protection that ended, or of another project or root,
/// keeps nothing.
#[test]
fn a_record_whose_path_is_protected_stays_and_is_not_counted() {
    for (held, source) in [
        ("Art/Sub/held.png", None), ("ART/sub", None), ("art", None), ("Art/Sub/HELD.png/below", None),
        ("elsewhere/x.png", Some("art/SUB/held.png")), ("ART/Sub/Held.png", Some("elsewhere/x.png")),
        ("\u{39f}\u{394}\u{39f}\u{3a3}", None), ("\u{3bf}\u{3b4}\u{3bf}\u{3c2}/x", None), ("\u{3bf}\u{3b4}\u{3bf}\u{3c3}", None),
    ] {
        let mut db = Db::new();
        let path = if held.is_ascii() { "Art/Sub/held.png" } else { "\u{39f}\u{3b4}\u{3bf}\u{3c3}" };
        asset(&db.conn(), 20, 7, path, AT);
        asset(&db.conn(), 21, 7, "Art2/free.png", AT);
        let holding = hold(&mut db, 1, 7, ROOT, held, source);
        assert_eq!(removed(&mut db, 7), (vec![21], vec![]), "{held:?}");
        assert!(db.number("SELECT count(*) FROM assets WHERE id = 20") == 1, "{held:?}");
        db.write(|w| {
            w.record_item(
                &holding,
                0,
                &ItemOutcome {
                    state: ItemState::NotApplied,
                    stage_name: None,
                    stage_length: None,
                    retained_slot: None,
                    retained_kind: None,
                    pending: false,
                    detail: None,
                },
            )
        });
        assert!(removed(&mut db, 7).0.contains(&20), "{held:?}");
    }
    for (project, root, path) in [(9, ROOT, "a.png"), (7, "native", "a.png"), (7, ROOT, "a.pn"), (7, ROOT, "b/a.png")] {
        let mut db = Db::new();
        asset(&db.conn(), 20, 7, "a.png", AT);
        hold(&mut db, 1, project, root, path, None);
        assert_eq!(removed(&mut db, 7).0, [20], "{project} {root} {path}");
    }
}

/// The evidence of an outgoing writer protects as native work does, by each of
/// its three paths and until it is dispensable: recovery may put a file back
/// where one is missing now.
#[test]
fn a_record_that_recovery_evidence_names_stays_until_the_evidence_is_dispensable() {
    let greek = "\u{39f}\u{3b4}\u{3bf}\u{3c3}";
    for (path, held) in [
        ("Art/Sub/held.png", "Art/Sub/held.png"), ("Art/Sub/held.png", "ART/sub/HELD.png"), ("Art/Sub/held.png", "art"),
        ("Art/Sub/held.png", "ART/Sub"), ("Art/Sub/held.png", "Art/Sub/HELD.png/below"), (greek, "\u{39f}\u{394}\u{39f}\u{3a3}"),
        (greek, "\u{3bf}\u{3b4}\u{3bf}\u{3c2}/x"),
    ] {
        for column in 0..3 {
            for lifecycle in ["intent", "recovery-critical"] {
                let mut db = Db::new();
                let conn = db.conn();
                asset(&conn, 20, 7, path, AT);
                asset(&conn, 21, 7, "Art2/free.png", AT);
                let mut paths = [None; 3];
                paths[column] = Some(held);
                evidence(&conn, "e1", 7, lifecycle, paths);
                let what = format!("{held:?} in column {column}, {lifecycle}");
                assert_eq!(removed(&mut db, 7), (vec![21], vec![]), "{what}");
                assert_eq!(left(&db), "20,90", "{what}");
                conn.execute("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'", []).unwrap();
                assert_eq!(removed(&mut db, 7), (vec![20], vec![]), "{what}");
            }
        }
    }
    // Another project's keeps nothing here, nor does a path that only begins alike.
    for (project, held) in [(9, "a.png"), (7, "a.pn"), (7, "b/a.png")] {
        let mut db = Db::new();
        asset(&db.conn(), 20, 7, "a.png", AT);
        evidence(&db.conn(), "e1", project, "intent", [Some(held); 3]);
        assert_eq!(removed(&mut db, 7).0, [20], "{project} {held}");
    }
}

/// A protected record of a published release is not told as the release's.
#[test]
fn a_published_record_that_evidence_names_is_no_candidate() {
    let mut db = Db::new();
    let conn = db.conn();
    asset(&conn, 20, 7, "out.png", AT);
    conn.execute_batch(
        "INSERT INTO releases (id, project_id, title, published_date) VALUES (1, 7, 'out', '2026-01-01');
         INSERT INTO release_assets (release_id, asset_id) VALUES (1, 20);",
    )
    .unwrap();
    evidence(&conn, "e1", 7, "intent", [None, None, Some("OUT.png")]);
    assert_eq!(removed(&mut db, 7), (vec![], vec![]));
    evidence(&conn, "e2", 7, "dispensable", [Some("out.png"); 3]);
    conn.execute("DELETE FROM processing_recovery_evidence WHERE evidence_id = 'e1'", []).unwrap();
    assert_eq!(removed(&mut db, 7), (vec![], vec![20]));
}

/// Every path of the evidence is measured, by its number and its bytes, and
/// what another writer records after the measuring is refused storage, not
/// overlooked: the removal is measured again.
#[test]
fn evidence_is_measured_and_may_not_outgrow_it() {
    let mut db = Db::new();
    let conn = db.conn();
    asset(&conn, 20, 7, "a.png", AT);
    let nothing = db.write(|w| w.missing_size(7, ROOT));
    assert_eq!((nothing.protected, nothing.protected_bytes, nothing.longest), (0, 0, 5));
    evidence(&conn, "e1", 7, "intent", [Some("abc"), None, Some("\u{3a3}\u{3a3}\u{3a3}\u{3a3}")]);
    evidence(&conn, "e2", 7, "recovery-critical", [Some("a"), Some("b"), Some("c")]);
    evidence(&conn, "e3", 7, "dispensable", [Some(&"x".repeat(900)); 3]);
    hold(&mut db, 1, 7, ROOT, "to", Some("from"));
    let some = db.write(|w| w.missing_size(7, ROOT));
    assert_eq!((some.protected, some.protected_bytes, some.longest), (7, 3 + 8 + 3 + 6, 8));

    let measured = db.write(|w| w.missing_bytes(7, ROOT));
    let long = "y".repeat(1_000);
    for at in 0..20 {
        evidence(&conn, &format!("later{at}"), 7, "intent", [Some(&long); 3]);
    }
    assert!(matches!(db.write(|w| w.remove_missing(7, ROOT, measured)), Attempt::Outgrown));
    assert_eq!(left(&db), "20,90");
    assert_eq!(removed(&mut db, 7).0, [20]);

    // The shortest paths there are, of which the places take the most.
    let mut db = Db::new();
    let conn = db.conn();
    asset(&conn, 20, 7, "z", AT);
    conn.execute_batch("BEGIN").unwrap();
    for at in 0..2_000 {
        evidence(&conn, &format!("e{at}"), 7, "intent", [Some("a"), Some("b"), Some("c")]);
    }
    conn.execute_batch("COMMIT").unwrap();
    assert_eq!(removed(&mut db, 7).0, [20]);
}

/// A failure part-way leaves every record, and what grew beyond what was
/// measured removes nothing.
#[test]
fn it_is_all_or_nothing_within_what_was_measured() {
    let mut db = Db::new();
    let conn = db.conn();
    for id in 10..13 {
        asset(&conn, id, 7, &format!("{id}.png"), AT);
    }
    let measured = db.write(|w| w.missing_bytes(7, ROOT));
    assert!(matches!(db.write(|w| w.remove_missing(7, ROOT, measured - SLACK - 1)), Attempt::Outgrown));
    assert_eq!(left(&db), "10,11,12,90");
    conn.execute_batch("CREATE TRIGGER last BEFORE DELETE ON assets WHEN OLD.id = 12 BEGIN SELECT RAISE(ABORT, 'injected'); END").unwrap();
    assert!(db.store.write(|w| w.remove_missing(7, ROOT, measured)).is_err());
    assert_eq!(left(&db), "10,11,12,90");
    conn.execute_batch("DROP TRIGGER last").unwrap();
    assert_eq!(removed(&mut db, 7).0, [12, 11, 10]);
}

/// The records come in the index's own order: nothing is sorted, whatever
/// their number.
#[test]
fn the_records_are_read_in_order_without_a_sort() {
    let db = Db::new();
    let conn = db.conn();
    let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {MISSING}")).unwrap();
    let steps: Vec<String> = plan.query_map([7], |row| row.get(3)).unwrap().collect::<Result<_, _>>().unwrap();
    assert!(steps.iter().any(|step| step.contains("idx_assets_missing")), "{steps:?}");
    assert!(!steps.iter().any(|step| step.contains("TEMP B-TREE")), "{steps:?}");
}

/// Ids of any size are told exactly, in either direction, and more than fit a
/// reply not at all: they are then only counted.
#[test]
fn the_ids_are_told_exactly_or_not_at_all() {
    let mut list = Ids::within(64);
    let every = [1, 2, 64, 63, 1 << 53, 1, 4_000_000_000, i64::MAX, 1];
    every.iter().for_each(|id| list.add(*id));
    assert_eq!(ids(&list.listed(true)), every);

    let mut full = Ids::within(3);
    (1..=3).for_each(|id| full.add(id * 64));
    assert!(full.full && full.bytes.len() <= full.bytes.capacity(), "{:?}", full.bytes);
    assert_eq!(full.count, 3);
}

/// The largest removals hold no more than what is measured of them, and what
/// each tells fits one reply.
#[test]
fn the_largest_removals_fit_what_is_measured_and_one_reply() {
    // Names whose lowercase takes half as much again as they do.
    let long = |at: i64| format!("{}/{at}", "\u{23a}".repeat(120));
    // With `staying` all but one record is a published release's.
    for (records, items, evidences, step, staying) in [
        (10_000, 0, 0, 1, false), (10_000, 500, 500, 1 << 30, false), (10_000, 0, 0, 1, true), (300, 5_000, 0, 1, false), (300, 0, 5_000, 1, false),
        (300, 2_000, 2_000, 1, false), (1, 1, 0, 1, false), (1, 0, 1, 1, false), (0, 1_000, 1_000, 1, false),
    ] {
        let mut db = Db::new();
        let conn = db.conn();
        conn.execute_batch("BEGIN").unwrap();
        for at in 0..records {
            asset(&conn, 1_000 + at * step, 7, &long(at), AT);
        }
        conn.execute(
            "INSERT INTO native_operations (operation_id, label, project_id, root_label, private_dir, generation, phase, created_at, updated_at)
             VALUES (?1, 'test', 7, 'projects', 'd', ?2, 'executing', 1, 1)",
            ["1".repeat(32), crate::persistence::tests::GENERATION.to_owned()],
        )
        .unwrap();
        for at in 0..items {
            conn.execute(
                "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending) VALUES (?1, ?2, 'move', ?3, ?4, 'planned', 1)",
                params!["1".repeat(32), at, format!("held/{}", long(at)), long(1_000_000 + at)],
            )
            .unwrap();
        }
        for at in 0..evidences {
            let paths = [2_000_000, 3_000_000, 4_000_000].map(|from| format!("kept/{}", long(from + at)));
            evidence(&conn, &format!("e{at}"), 7, "intent", [Some(&paths[0]), Some(&paths[1]), Some(&paths[2])]);
        }
        if staying {
            conn.execute_batch(
                "INSERT INTO releases (id, project_id, title, published_date) VALUES (1, 7, 'out', '2026-01-01');
                 INSERT INTO release_assets (release_id, asset_id) SELECT 1, id FROM assets WHERE project_id = 7 AND id > 1000;",
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        let size = db.write(|w| w.missing_size(7, ROOT)).bytes();
        let (done, peak) = crate::allocations::measure_charged(|| db.write(|w| w.remove_missing(7, ROOT, size)));
        let Attempt::Decided(Ok(done)) = done else { panic!("{records} of {items} and {evidences}") };
        assert!(peak <= size, "{records} beside {items} and {evidences}: {peak} of {size} bytes");
        assert!(done.told_bytes() <= size);
        if staying {
            assert_eq!((done.removed.count, done.published.count), (1, records as u64 - 1));
            continue;
        }
        assert_eq!((done.removed.count, done.published.count), (records as u64, 0));
        assert_eq!(done.removed.ids.is_some(), step == 1, "five bytes for each of so many do not fit");
        if step == 1 {
            assert_eq!(ids(&done.removed), (1_000..1_000 + records).rev().collect::<Vec<_>>());
        }
    }
}
