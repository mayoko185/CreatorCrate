use super::super::{Settings, Submitted, image_settings};
use super::*;
use crate::persistence::creation::tests::Db;

fn meta(db: &Db, key: &str) -> Option<String> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'"))
}

fn record(db: &Db) -> Value {
    serde_json::from_str(&meta(db, REBUILD_KEY).expect("a record")).unwrap()
}

fn store(db: &Db, value: &str) {
    db.conn().execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [REBUILD_KEY, value]).unwrap();
}

fn with(db: &Db, changes: &[(&str, Value)]) {
    let mut record = record(db);
    for (name, value) in changes {
        record[*name] = value.clone();
    }
    store(db, &record.to_string());
}

/// The images 90, 95, 96 and 97 a rebuild visits, among others it does not.
fn db() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "UPDATE projects SET project_dir = 'q', status = 'archived' WHERE id = 9;
             UPDATE assets SET mime_type = 'image/png' WHERE id = 90;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES
                 (91, 9, 'gone.png', 'gone.png', 'png', 'image/png', 1, '2026-01-01', 0), (92, 9, 'a.txt', 'a.txt', 'txt', 'text/plain', 1, '2026-01-01', 1),
                 (93, 7, 'a.png', 'a.png', 'png', 'image/png', 1, '2026-01-01', 1), (94, 9, 'a.webm', 'a.webm', 'webm', 'video/webm', 1, '2026-01-01', 1),
                 (95, 9, 'b.JPEG', 'b', 'JPEG', 'image/jpeg', 1, '2026-01-01', 1), (96, 9, 'b.cbz', 'b', 'cbz', 'application/zip', 1, '2026-01-01', 1),
                 (97, 9, 'b.kra', 'b', 'kra', 'application/x-krita', 1, '2026-01-01', 1), (98, 9, 'b.gif', 'b', 'gif', 'image/png', 1, '2026-01-01', 1);
             DELETE FROM app_meta WHERE key LIKE 'images.%';",
        )
        .unwrap();
    db
}

/// A Settings save of the largest preview alone.
fn dimension(db: &mut Db, value: &str) -> bool {
    let images = image_settings().map(|name| (name == "previewMaxDimension").then(|| Submitted::One(value.to_owned())));
    let settings = Settings { pages: Vec::new(), images: Some(images), clock_format: None, note_revisions: None, rebuilds: true };
    db.write(|w| w.save_settings(&settings)).unwrap().rebuild_queued
}

fn run(db: &Db) -> String {
    record(db)["runId"].as_str().unwrap().to_owned()
}

/// A manual run that was started.
fn started() -> (Db, String) {
    let mut db = db();
    db.write(|w| w.queue_rebuild()).unwrap();
    let id = run(&db);
    assert!(db.write(|w| w.claim_rebuild(&id)));
    (db, id)
}

fn standing(cursor: i64, succeeded: i64, failed: i64, skipped: i64) -> Progress {
    let failures = (0..failed).map(|at| Failure { asset: at + 1, message: format!("\"no\" {at}") }).collect();
    Progress { cursor, attempted: succeeded + failed, succeeded, failed, skipped, failures }
}

#[test]
fn a_record_is_written_in_one_form_and_trusted_whole_or_not_at_all() {
    let (mut db, id) = started();
    assert!(db.write(|w| w.checkpoint_rebuild(&id, standing(95, 1, 1, 0))));
    assert!(db.write(|w| w.fail_rebuild(&id, "why")));
    let policy = r#"{"thumbnail":{"format":"webp","webpQuality":80,"maxDimension":256},"preview":{"format":"webp","webpQuality":90,"maxDimension":1600}}"#;
    let text = meta(&db, REBUILD_KEY).unwrap();
    assert_eq!(
        text.replace(&id, "R"),
        format!(
            r#"{{"version":1,"runId":"R","mode":"manual","phase":"failed","previousPolicy":null,"targetPolicy":{policy},"reconcileAll":false,"cursor":95,"upperBound":97,"total":4,"attempted":2,"succeeded":1,"failed":1,"skipped":0,"failures":[{{"assetId":1,"message":"\"no\" 0"}}],"started":true,"runnerError":"why"}}"#
        )
    );
    assert_eq!(db.store.rebuild_standing().unwrap(), Ok(Some((text.clone(), true))));
    let whole: Value = serde_json::from_str(&text).unwrap();
    for (member, value) in [
        ("version", json!(9)), ("runId", json!("")), ("runId", json!(4)), ("mode", json!("auto")), ("phase", json!("paused")), ("previousPolicy", json!({})),
        ("targetPolicy", json!(null)), ("reconcileAll", json!("false")), ("cursor", json!(98)), ("cursor", json!(-1)), ("upperBound", json!(1.5)), ("total", json!("4")),
        ("attempted", json!(1_i64 << 53)), ("failures", json!({})), ("failures", json!([1])), ("failures", json!(vec![json!({ "assetId": 1, "message": "" }); 9])),
    ] {
        let mut record = whole.clone();
        record[member] = value.clone();
        assert!(Rebuild::parse(&record.to_string()).is_none(), "{member}: {value}");
        record.as_object_mut().unwrap().remove(member);
        assert!(Rebuild::parse(&record.to_string()).is_none(), "without {member}");
    }
    let mut policy = whole.clone();
    policy["targetPolicy"]["preview"]["webpQuality"] = json!("90");
    assert!(Rebuild::parse(&policy.to_string()).is_none(), "a number is no text");
    // What earlier versions of the application wrote beside these.
    let mut more = whole;
    (more["runnerError"], more["started"], more["reason"], more["note"]) = (json!(null), json!(false), json!("publication-repair"), json!({ "a": [1] }));
    let more = Rebuild::parse(&more.to_string()).unwrap();
    assert_eq!((more.error, more.started, more.repair), (None, false, true));
}

#[test]
fn a_rebuild_visits_present_images_and_comics_page_by_page() {
    let db = db();
    let ids = |cursor, upper| db.store.rebuild_page(cursor, upper).unwrap().iter().map(|image| image["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!((ids(0, 99), ids(90, 96), ids(97, 99)), (vec![90, 95, 96, 97], vec![95, 96], vec![]));
    let told = db.store.rebuild_page(0, 90).unwrap();
    assert_eq!(told[0], json!({ "id": 90, "project_id": 9, "extension": "png", "source_animated": null, "is_present": 1, "relative_path": "a.png", "size_bytes": told[0]["size_bytes"], "modified_at": told[0]["modified_at"] }));
    for asset in 1_000..1_040 {
        db.conn()
            .execute(
                "INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present)
                 VALUES (?1, 9, ?1 || ?2, 'x', 'png', 'image/png', 1, '2026-01-01', 1)",
                params![asset, "\u{1}".repeat(if asset < 1_005 { 4_000 } else { 1 })],
            )
            .unwrap();
    }
    let (mut cursor, mut seen) = (999, 0);
    loop {
        let page = db.store.rebuild_page(cursor, 9_999).unwrap();
        let Some(last) = page.last() else { break };
        assert!(page.len() as i64 <= IMAGES_PAGE && (json!(page).to_string().len() as u64) < crate::jobs::resources::READ_RESULT_BYTES - 1_024);
        (cursor, seen) = (last["id"].as_i64().unwrap(), seen + page.len());
    }
    assert_eq!(seen, 40, "however long the paths, each once");
}

/// Everything that replaces a run ends what its worker may write.
#[test]
fn a_run_that_was_replaced_writes_nothing_more() {
    let replacements: [(&str, fn(&mut Db)); 3] = [
        ("a Settings save", |db| assert!(dimension(db, "800"))),
        ("a rebuild a user asks for", |db| db.write(|w| w.queue_rebuild()).unwrap()),
        ("another policy alone", |db| {
            db.conn().execute("INSERT INTO app_meta (key, value) VALUES ('images.preview.webp_quality', '11')", []).unwrap();
        }),
    ];
    for (what, replace) in replacements {
        let (mut db, id) = started();
        assert!(db.write(|w| w.checkpoint_rebuild(&id, standing(90, 1, 0, 0))));
        replace(&mut db);
        let after = meta(&db, REBUILD_KEY);
        assert!(!db.write(|w| w.checkpoint_rebuild(&id, standing(95, 2, 0, 0))), "{what}");
        assert!(!db.write(|w| w.finish_rebuild(&id)), "{what}");
        assert!(!db.write(|w| w.claim_rebuild(&id)), "{what}");
        if run(&db) != id {
            assert!(!db.write(|w| w.fail_rebuild(&id, "late")), "{what}");
        }
        assert_eq!(meta(&db, REBUILD_KEY), after, "{what}");
    }
    let mut none = db();
    assert!(!none.write(|w| w.claim_rebuild("x")));
    assert_eq!(meta(&none, REBUILD_KEY), None);
}

#[test]
fn a_run_goes_from_its_claim_to_its_end_and_never_back() {
    let (mut db, id) = started();
    assert!(!db.write(|w| w.claim_rebuild(&id)), "once");
    assert_eq!((&record(&db)["phase"], &record(&db)["started"]), (&json!("running"), &json!(true)));
    let next = standing(95, 1, 1, 0);
    for _ in 0..2 {
        assert!(db.write(|w| w.checkpoint_rebuild(&id, next.clone())), "where it stands may be said twice");
    }
    let before = meta(&db, REBUILD_KEY);
    for (why, wrong) in [
        ("an earlier image", Progress { cursor: 90, ..next.clone() }),
        ("beyond the last one", Progress { cursor: 98, ..next.clone() }),
        ("fewer succeeded", Progress { succeeded: 0, attempted: 1, ..next.clone() }),
        ("more tried than ended", Progress { attempted: 3, ..next.clone() }),
        ("a failure forgotten", Progress { failures: Vec::new(), ..next.clone() }),
    ] {
        assert!(db.store.write(|w| w.checkpoint_rebuild(&id, wrong.clone())).is_err(), "{why}");
        assert_eq!(meta(&db, REBUILD_KEY), before, "{why}");
    }
    assert!(db.write(|w| w.finish_rebuild(&id)));
    assert_eq!(record(&db)["phase"], "completed_with_failures");
    assert!(!db.write(|w| w.finish_rebuild(&id)) && !db.write(|w| w.fail_rebuild(&id, "late")) && !db.write(|w| w.checkpoint_rebuild(&id, next.clone())));
    let (mut db, id) = started();
    assert!(db.write(|w| w.finish_rebuild(&id)));
    assert_eq!(record(&db)["phase"], "completed");
}

#[test]
fn a_start_takes_up_what_was_left() {
    let recover = |db: &mut Db, restart| db.write(|w| w.recover_rebuild(restart));
    let mut db = db();
    assert!(!recover(&mut db, true));
    assert_eq!(meta(&db, REBUILD_KEY), None, "nothing was left");
    for broken in ["", "{bad json", r#"{"version":9,"cursor":999}"#, r#"{"version":1,"runId":"old","mode":"manual","phase":"running","cursor":2}"#, &" ".repeat(20_000)] {
        store(&db, broken);
        assert_eq!(db.store.rebuild_standing().unwrap(), Err(()));
        assert!(recover(&mut db, false));
        let record = record(&db);
        assert_eq!((&record["mode"], &record["phase"], &record["previousPolicy"], &record["reconcileAll"]), (&json!("automatic"), &json!("queued"), &json!(null), &json!(true)), "{broken:.9}");
        assert_eq!((&record["cursor"], &record["total"], record.get("reason")), (&json!(0), &json!(4), None));
    }

    // An automatic run goes over everything again, unless the process is the same.
    let id = run(&db);
    for restart in [false, true] {
        with(&db, &[("phase", json!("running")), ("cursor", json!(90)), ("attempted", json!(1)), ("succeeded", json!(1)), ("upperBound", json!(95)), ("started", json!(true))]);
        assert!(recover(&mut db, restart));
        let record = record(&db);
        let expected = if restart { [json!(0), json!(0), json!(97)] } else { [json!(90), json!(1), json!(95)] };
        assert_eq!([&record["cursor"], &record["succeeded"], &record["upperBound"]], [&expected[0], &expected[1], &expected[2]]);
        assert_eq!((&record["phase"], &record["runId"], &record["started"]), (&json!("queued"), &json!(id), &json!(true)));
    }
    // One a user asked for, and one that failed, go on where they stood.
    for (mode, phase) in [("manual", "running"), ("automatic", "failed"), ("manual", "failed")] {
        with(&db, &[("mode", json!(mode)), ("phase", json!(phase)), ("cursor", json!(90)), ("runnerError", json!("why"))]);
        assert!(recover(&mut db, true));
        assert_eq!((&record(&db)["phase"], &record(&db)["cursor"], record(&db).get("runnerError")), (&json!("queued"), &json!(90), None), "{mode} {phase}");
    }
    for phase in ["completed", "completed_with_failures"] {
        with(&db, &[("phase", json!(phase))]);
        assert!(!recover(&mut db, true), "{phase}");
    }
    // A run for a policy that is no longer in effect.
    with(&db, &[("phase", json!("running"))]);
    db.conn().execute("INSERT INTO app_meta (key, value) VALUES ('images.preview.max_dimension', '800')", []).unwrap();
    assert!(recover(&mut db, false));
    let record = record(&db);
    assert_eq!((&record["previousPolicy"]["preview"]["maxDimension"], &record["targetPolicy"]["preview"]["maxDimension"]), (&json!(1600), &json!(800)));
    assert!(record["reconcileAll"] == true && record["runId"] != json!(id));
}

/// A repair replaces an automatic run and keeps what that one began from.
#[test]
fn a_repair_keeps_the_baseline_of_the_run_it_replaces() {
    let mut db = db();
    assert!(dimension(&mut db, "800"));
    let first = run(&db);
    assert_eq!(db.write(|w| w.queue_publication_repair()), Admission::Queued, "a run of one change does not visit every image");
    let repair = record(&db);
    assert!(repair["runId"] != json!(first) && repair["reconcileAll"] == true && repair["reason"] == "publication-repair");
    assert_eq!(repair["previousPolicy"]["preview"]["maxDimension"], 1600);
    assert_eq!(db.write(|w| w.queue_publication_repair()), Admission::Covered);
    // A Settings save over the repair still has every image looked at.
    assert!(dimension(&mut db, "1000"));
    let next = record(&db);
    assert_eq!((&next["reconcileAll"], next.get("reason"), &next["previousPolicy"]["preview"]["maxDimension"]), (&json!(true), None, &json!(1600)));
}
