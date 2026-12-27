use std::sync::atomic::AtomicBool;

use super::*;
use crate::persistence::creation::tests::Db;

fn meta(db: &Db, key: &str) -> Option<String> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'"))
}

fn set(db: &Db, key: &str, value: &str) {
    db.conn()
        .execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, value])
        .unwrap();
}

fn one(value: &str) -> Option<Submitted> {
    Some(Submitted::One(value.to_owned()))
}

/// A save of nothing but `images`, by name.
fn images(submitted: &[(&str, &str)]) -> Settings {
    let named = image_settings().map(|name| submitted.iter().find(|(known, _)| *known == name).and_then(|(_, value)| one(value)));
    Settings { pages: Vec::new(), images: Some(named), clock_format: None, note_revisions: None, rebuilds: true }
}

fn record(db: &Db) -> Value {
    serde_json::from_str(&meta(db, REBUILD_KEY).expect("a rebuild record")).unwrap()
}

/// The images of project 9 a rebuild visits: `90` alone, of three.
fn db() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "UPDATE projects SET project_dir = 'q' WHERE id = 9;
             UPDATE assets SET mime_type = 'image/png' WHERE id = 90;
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present) VALUES
                 (91, 9, 'gone.png', 'gone.png', 'png', 'image/png', 1, '2026-01-01', 0), (92, 9, 'a.txt', 'a.txt', 'txt', 'text/plain', 1, '2026-01-01', 1);
             DELETE FROM app_meta WHERE key LIKE 'page_defaults%' OR key LIKE 'images.%' OR key IN ('display.clock_format', 'notes.revision_retention_count');",
        )
        .unwrap();
    db
}

#[test]
fn a_complete_save_writes_everything_or_nothing() {
    let mut db = db();
    let page = |page: Page, submitted: &[Option<Submitted>]| (page, submitted.to_vec());
    let settings = Settings {
        pages: vec![
            page(Page::NewProject, &[one("planned"), None]),
            page(Page::Releases, &[one("title"), one("desc")]),
            page(Page::Calendar, &[None, one("planned"), None]),
        ],
        images: images(&[("thumbnailWebpQuality", "070")]).images,
        clock_format: one("12h"),
        note_revisions: one("25"),
        rebuilds: true,
    };
    let saved = db.write(|w| w.save_settings(&settings)).unwrap();
    let expected = [("notes", 1), ("display", 1), ("images", 1), ("new_project", 1), ("releases", 2), ("calendar", 1)];
    assert_eq!((saved.changed.as_slice(), saved.rebuild_queued), (&expected[..], true));
    for (key, value) in [
        (NOTE_REVISIONS_KEY, "25"),
        (CLOCK_FORMAT_KEY, "12h"),
        ("images.thumbnail.webp_quality", "70"),
        ("images.preview.format", "webp"),
        // Not submitted for a page that was: the value in effect.
        ("page_defaults.new_project.project_type", "images"),
        ("page_defaults.calendar.view", "grid"),
        // Written without stating a generation, both outdate what did.
        ("page_defaults_generation.releases", "1"),
        ("page_defaults_generation.calendar", "1"),
    ] {
        assert_eq!(meta(&db, key).as_deref(), Some(value), "{key}");
    }
    let again = db.write(|w| w.save_settings(&settings)).unwrap();
    assert_eq!(again, SettingsSaved::default(), "nothing changed, and no image is made again");

    let before = db.text("SELECT group_concat(key || value) FROM app_meta");
    let refused = Settings {
        pages: vec![page(Page::NewProject, &[one("gone"), one("images")]), page(Page::Calendar, &[one("table"), None, None])],
        images: images(&[("thumbnailFormat", "gif"), ("previewMaxDimension", "99999999999999999999")]).images,
        clock_format: Some(Submitted::Unusable),
        note_revisions: one("0"),
        rebuilds: true,
    };
    let refusal = db.write(|w| w.save_settings(&refused)).unwrap_err();
    let told: Vec<_> = refusal.fields.iter().map(|field| (field.field, field.message.as_str())).collect();
    let expected = [
        ("new_project.status", "This value is not supported."),
        ("calendar.view", "This value is not supported."),
        ("thumbnailFormat", "Thumbnail format must be webp, png."),
        ("previewMaxDimension", "Maximum dimension must be an integer from 320 to 2560."),
        ("clockFormat", "Clock format must be 12h or 24h."),
    ];
    assert_eq!((refusal.code, told.as_slice()), (INVALID, &expected[..]));
    // Once everything else can be saved, the revisions are told on their own.
    let revisions = Settings { pages: Vec::new(), images: None, clock_format: one("24h"), note_revisions: one("1.5"), rebuilds: true };
    let refusal = db.write(|w| w.save_settings(&revisions)).unwrap_err();
    assert_eq!((refusal.code, refusal.fields[0].field), (NOTE_REVISIONS_INVALID, "revisionRetention"));
    assert_eq!(db.text("SELECT group_concat(key || value) FROM app_meta"), before);
}

#[test]
fn image_values_are_the_applications_own() {
    for (name, accepted, refused) in [
        ("thumbnailFormat", vec!["webp", "png"], vec!["original", "", "WEBP"]),
        ("thumbnailWebpQuality", vec!["1", "95"], vec!["0", "96", "-1", "1.5", "", " 5", "+5"]),
        ("thumbnailMaxDimension", vec!["64", "512"], vec!["63", "513"]),
        ("previewFormat", vec!["original"], vec!["gif"]),
        ("previewMaxDimension", vec!["320", "0002560"], vec!["2561", "18446744073709551616"]),
    ] {
        let setting = IMAGE_SETTINGS.iter().find(|setting| setting.name == name).unwrap();
        for value in accepted {
            assert!(setting.accepts(value).is_some(), "{name} {value:?}");
        }
        for value in refused {
            assert_eq!(setting.accepts(value), None, "{name} {value:?}");
        }
    }
    assert_eq!(IMAGE_SETTINGS[5].message(), "Maximum dimension must be an integer from 320 to 2560.");
    assert_eq!(IMAGE_SETTINGS[1].message(), "WebP quality must be an integer from 1 to 95.");
}

/// A changed policy and the rebuild it needs are recorded together; a change
/// that alters no image queues none, and neither does an installation that
/// makes none.
#[test]
fn a_changed_policy_records_its_rebuild_in_the_same_transaction() {
    let mut db = db();
    let saved = db.write(|w| w.save_settings(&images(&[("previewMaxDimension", "800")]))).unwrap();
    assert!(saved.rebuild_queued);
    let queued = record(&db);
    let run = queued["runId"].as_str().unwrap().to_owned();
    assert!(run.len() == 36 && run.as_bytes()[14] == b'4' && matches!(run.as_bytes()[19], b'8' | b'9' | b'a' | b'b'), "{run}");
    // Exactly what the worker compares and advances.
    assert_eq!(
        meta(&db, REBUILD_KEY).unwrap().replace(&run, "R"),
        concat!(
            r#"{"version":1,"runId":"R","mode":"automatic","phase":"queued","#,
            r#""previousPolicy":{"thumbnail":{"format":"webp","webpQuality":80,"maxDimension":256},"preview":{"format":"webp","webpQuality":90,"maxDimension":1600}},"#,
            r#""targetPolicy":{"thumbnail":{"format":"webp","webpQuality":80,"maxDimension":256},"preview":{"format":"webp","webpQuality":90,"maxDimension":800}},"#,
            r#""reconcileAll":false,"cursor":0,"upperBound":90,"total":1,"attempted":0,"succeeded":0,"failed":0,"skipped":0,"failures":[]}"#
        )
    );
    db.conn().execute("DELETE FROM app_meta WHERE key = ?1", [REBUILD_KEY]).unwrap();
    for (submitted, rebuilds, queues) in [
        // A quality only WebP has, while both kinds are PNG but for animations.
        (vec![("thumbnailFormat", "png"), ("previewFormat", "png")], false, false),
        (vec![("thumbnailWebpQuality", "10")], true, false),
        (vec![("previewWebpQuality", "10")], true, true),
        (vec![("previewMaxDimension", "800")], true, false),
    ] {
        let settings = Settings { rebuilds, ..images(&submitted) };
        assert_eq!(db.write(|w| w.save_settings(&settings)).unwrap().rebuild_queued, queues, "{submitted:?}");
        assert_eq!(meta(&db, REBUILD_KEY).is_some(), queues, "{submitted:?}");
        db.conn().execute("DELETE FROM app_meta WHERE key = ?1", [REBUILD_KEY]).unwrap();
    }
}

#[test]
fn what_is_made_again_follows_what_is_made() {
    let policy = |text: [&str; IMAGES]| Policy::of(&text.map(str::to_owned));
    let base = ["webp", "80", "256", "webp", "90", "1600"];
    for (change, differs) in [
        (base, false),
        (["webp", "81", "256", "webp", "90", "1600"], true),
        (["png", "80", "256", "webp", "90", "1600"], true),
        // The original shown instead needs no preview, but Krita's is as before.
        (["webp", "80", "256", "original", "90", "1600"], false),
        (["webp", "80", "256", "original", "10", "320"], false),
        (["webp", "80", "256", "png", "90", "1600"], true),
    ] {
        assert_eq!(policy(base).differs_from(&policy(change)), differs, "{change:?}");
    }
    let original = policy(["webp", "80", "256", "original", "50", "1000"]);
    assert!(original.differs_from(&policy(base)));
}

/// A successor of an unfinished run never trusts what that run may have made.
#[test]
fn a_successor_of_an_unfinished_run_compares_from_where_that_run_began() {
    let unfinished = |db: &Db, changes: &[(&str, Value)]| {
        let mut record = record(db);
        for (name, value) in changes {
            record[*name] = value.clone();
        }
        set(db, REBUILD_KEY, &record.to_string());
    };
    let dimension = |record: &Value, policy: &str| record[policy]["preview"]["maxDimension"].as_i64();
    for (changes, baseline, all) in [
        // Not started: its images are still those of the policy before it.
        (vec![], Some(1600), false),
        (vec![("started", true.into())], Some(1600), true),
        (vec![("phase", "running".into())], Some(1600), true),
        (vec![("phase", "failed".into()), ("cursor", 4.into())], Some(1600), true),
        (vec![("reconcileAll", true.into())], Some(1600), true),
        (vec![("previousPolicy", Value::Null)], None, true),
        (vec![("mode", "manual".into())], Some(800), false),
        // Finished: only the change since counts.
        (vec![("phase", "completed".into())], Some(800), false),
        (vec![("phase", "failed".into()), ("cursor", 90.into())], Some(800), false),
    ] {
        let mut db = db();
        db.write(|w| w.save_settings(&images(&[("previewMaxDimension", "800")]))).unwrap();
        let first = record(&db)["runId"].clone();
        unfinished(&db, &changes);
        assert!(db.write(|w| w.save_settings(&images(&[("previewMaxDimension", "1000")]))).unwrap().rebuild_queued);
        let next = record(&db);
        assert_eq!((dimension(&next, "previousPolicy"), dimension(&next, "targetPolicy")), (baseline, Some(1000)), "{changes:?}");
        assert_eq!((&next["reconcileAll"], &next["phase"]), (&Value::from(all), &Value::from("queued")), "{changes:?}");
        assert_ne!(next["runId"], first);
        // Back to where the unfinished run began: still unfinished.
        assert!(db.write(|w| w.save_settings(&images(&[("previewMaxDimension", "1600")]))).unwrap().rebuild_queued);
    }
    // What is no record fails the save, settings and all.
    let mut db = db();
    for broken in ["not json", "[]", r#"{"version":2}"#] {
        set(&db, REBUILD_KEY, broken);
        let failed = db.store.write(|w| w.save_settings(&images(&[("previewMaxDimension", "800")])));
        assert!(matches!(failed, Err(PersistenceError::Conflict(_))), "{broken}");
        assert_eq!(meta(&db, "images.preview.max_dimension"), None);
    }
    // A manual one replaces anything.
    db.write(|w| w.queue_rebuild()).unwrap();
    let manual = record(&db);
    assert_eq!((&manual["mode"], &manual["previousPolicy"], dimension(&manual, "targetPolicy")), (&Value::from("manual"), &Value::Null, Some(1600)));
}

#[test]
fn single_settings_tell_whether_they_changed() {
    let mut db = db();
    let (changed, tag) = db.write(|w| w.set_nsfw_filter(true)).unwrap();
    assert_eq!((changed, tag.map(|tag| tag.display_name)), (true, Some("NSFW".to_owned())));
    assert_eq!(db.write(|w| w.set_nsfw_filter(true)), Ok((false, None)));
    assert_eq!(db.write(|w| w.set_nsfw_filter(false)), Ok((true, None)));
    assert_eq!((meta(&db, NSFW_FILTER_KEY).as_deref(), db.number("SELECT COUNT(*) FROM tags")), (Some("0"), 4));

    for (value, expected) in [("all", Ok(false)), ("wip", Ok(true)), ("wip", Ok(false)), ("gone", Err("Global preference must be all or an enabled global category slug.")), ("WIP", Err("Global preference must be all or an enabled global category slug."))] {
        let told = db.write(|w| w.set_browser_default(value)).map_err(|refusal| refusal.fields[0].message.clone());
        assert_eq!(told, expected.map_err(str::to_owned), "{value}");
    }
    db.conn().execute("UPDATE asset_category_defaults SET enabled = 0 WHERE directory_slug = 'krz'", []).unwrap();
    for (value, expected) in [("__disabled__", Ok(false)), ("krz", Err("The selected preview category is disabled.")), ("wm", Ok(true)), ("", Err("Preview category must be Disabled or an enabled global category slug."))] {
        let told = db.write(|w| w.set_preview_category(value)).map_err(|refusal| refusal.fields[0].message.clone());
        assert_eq!(told, expected.map_err(str::to_owned), "{value}");
    }
    assert_eq!(db.write(|w| w.set_browser_default("krz")).unwrap_err().fields[0].message, "The selected global category is disabled.");
    assert_eq!((meta(&db, BROWSER_DEFAULT_KEY).as_deref(), meta(&db, PREVIEW_CATEGORY_KEY).as_deref()), (Some("wip"), Some("wm")));

    assert_eq!(db.write(|w| w.set_open_locally(None)), Ok(false));
    assert_eq!(db.write(|w| w.set_open_locally(Some("D:/Art/Projects//"))), Ok(true));
    assert_eq!(meta(&db, OPEN_LOCALLY_KEY).as_deref(), Some("D:\\Art\\Projects"));
    assert_eq!(db.write(|w| w.set_open_locally(Some("D:\\Art\\Projects"))), Ok(false));
    assert_eq!(db.write(|w| w.set_open_locally(None)), Ok(true));
    assert_eq!(meta(&db, OPEN_LOCALLY_KEY).as_deref(), Some(""));
}

#[test]
fn a_windows_folder_is_an_absolute_one_of_a_drive() {
    for (folder, message) in [
        ("", "is required."),
        ("C:\\a\0b", "must not contain a null byte."),
        ("C:\\a\tb", "must not contain control characters."),
        ("C:\\a\u{7f}", "must not contain control characters."),
        ("\\\\?\\C:\\a", "must not be a UNC path."),
        ("\\?\\C:\\a", "must not use a device prefix."),
        ("//server/share", "must not be a UNC path."),
        ("/home/me", "must be an absolute Windows drive path."),
        ("C:", "must be an absolute Windows drive path."),
        ("C:a\\b", "must be an absolute Windows drive path."),
        ("C:\\a\\..\\b", "must not contain traversal segments."),
        ("C:\\a:stream", "must not contain alternate data stream syntax."),
        ("C:\\", "must not be the drive root."),
    ] {
        assert_eq!(windows_folder(folder), Err(format!("Windows projects path {message}").as_str()), "{folder:?}");
    }
    assert_eq!(windows_folder("c:\\Größe/日本\\").as_deref(), Ok("c:\\Größe\\日本"));
}

fn records(store: &Store, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let stopping = AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    read(store, &mut out).unwrap();
    out.bytes().split(|byte| *byte == b'\n').filter(|line| !line.is_empty()).map(|line| serde_json::from_slice(line).unwrap()).collect()
}

/// A read tells what is stored as it is, valid or not, writes nothing for
/// what is not, and names no other project's.
#[test]
fn the_settings_are_read_as_they_are_stored() {
    let db = db();
    let long = format!("[\"{}\"]", "é\\\"".repeat(20_000));
    set(&db, "page_defaults.projects.tag", &long);
    set(&db, "page_defaults.projects.view", "table");
    set(&db, "page_defaults_generation.projects", "4");
    set(&db, "project_ownership_adoption", "not a setting");
    db.conn()
        .execute_batch(
            "INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES
                 (7, 'projectAssets', 'view', 'table'), (9, 'projectAssets', 'view', 'list');
             INSERT INTO project_page_default_scopes (project_id, page_key, active_scope) VALUES (7, 'projectAssets', 'project')
                 ON CONFLICT(project_id, page_key) DO UPDATE SET active_scope = 'project';
             INSERT INTO project_asset_browser_preferences (project_id, default_category_mode) VALUES (7, 'all')
                 ON CONFLICT(project_id) DO UPDATE SET default_category_mode = 'all', default_category_id = NULL;",
        )
        .unwrap();
    let before = db.number("SELECT COUNT(*) FROM project_page_defaults");
    let read = records(&db.store, |store, out| store.browse_settings(out, Some(7)));
    let of = |kind: u8| read.iter().filter(move |record| record[0] == kind).cloned().collect::<Vec<_>>();
    assert!(of(tag::SETTING).contains(&serde_json::json!([50, "page_defaults.projects.view", "table"])));
    assert!(of(tag::SETTING).contains(&serde_json::json!([50, "page_defaults_generation.projects", "4"])));
    assert!(!read.iter().any(|record| record[1] == "project_ownership_adoption"));
    let at = read.iter().position(|record| record[1] == "page_defaults.projects.tag").unwrap();
    let pieces = read[at + 1..].iter().take_while(|record| record[0] == tag::PIECE).map(|record| record[1].as_str().unwrap());
    assert_eq!([read[at][2].as_str().unwrap()].into_iter().chain(pieces).collect::<String>(), long);
    assert_eq!(of(tag::PROJECT_VALUE), [serde_json::json!([51, "projectAssets", "view", "table"])]);
    assert_eq!(of(tag::PROJECT_SCOPE), [serde_json::json!([52, "projectAssets", "project"])]);
    assert_eq!(of(tag::PREFERENCE), [serde_json::json!([53, "all", null])]);
    let categories: Vec<_> = of(tag::CATEGORY).iter().map(|record| (record[1].clone(), record[7].clone())).collect();
    assert_eq!(categories.first(), Some(&(1.into(), "final".into())));
    assert_eq!(categories.len(), 5);
    assert_eq!(db.number("SELECT COUNT(*) FROM project_page_defaults"), before);

    let everywhere = records(&db.store, |store, out| store.browse_settings(out, None));
    assert!(everywhere.iter().all(|record| ![tag::PROJECT_VALUE, tag::PROJECT_SCOPE, tag::PREFERENCE].map(Value::from).contains(&record[0])));
    assert_eq!(records(&db.store, |store, out| store.browse_rebuild(out)), Vec::<Value>::new());
    set(&db, REBUILD_KEY, "{}");
    assert_eq!(records(&db.store, |store, out| store.browse_rebuild(out)), [serde_json::json!([50, REBUILD_KEY, "{}"])]);
}
