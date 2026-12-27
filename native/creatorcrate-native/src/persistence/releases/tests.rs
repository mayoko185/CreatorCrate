//! The decisions about releases, against a real database with the
//! application's own schema.

use super::*;
use crate::persistence::creation::tests::Db;

/// Beside the projects of [`Db`]: project 7 with the assets 1 to 5, of which
/// 4 is missing and 3 is `b.png` of category 40; the releases 1 (planned, with
/// the assets 2, 1 and the missing 4), 2 (published), 3 (archived) and 4 (of
/// the archived project 8). Platforms `patreon` and `x` are configured.
pub(crate) fn planned() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            r##"UPDATE projects SET title = 'Seven', updated_at = 'before' WHERE id = 7;
             INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order) VALUES (40, 7, 'Art', 'art', 0);
             INSERT INTO assets (id, project_id, category_id, relative_path, filename, extension, mime_type, size_bytes, is_present) VALUES
                 (1, 7, 40, 'art/C.png', 'C.png', 'png', 'image/png', 10, 1), (2, 7, NULL, 'a.png', 'a.png', 'png', 'image/png', 20, 1),
                 (3, 7, 40, 'art/b.png', 'b.png', 'png', 'image/png', 30, 1), (4, 7, NULL, 'd.png', 'd.png', 'png', 'image/png', 40, 0),
                 (5, 7, 40, 'art/e.png', 'e.png', 'png', 'image/png', 50, 0);
             INSERT INTO releases (id, project_id, title, description, notes, planned_date, planned_time, patreon_url, published_date, archived_at, updated_at) VALUES
                 (1, 7, 'One', 'words', 'n', '2026-05-01', '10:00', 'https://a.example/1', NULL, NULL, 'before'),
                 (2, 7, 'Two', 'words', '', '2026-04-01', NULL, NULL, '2026-04-02', NULL, 'before'),
                 (3, 7, 'Three', '', '', NULL, NULL, NULL, NULL, '2026-01-01', 'before'),
                 (4, 8, 'Four', '', '', NULL, NULL, NULL, NULL, NULL, 'before');
             INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (1, 2, 'primary', 0), (1, 1, 'preview', 5), (1, 4, 'attachment', 7);
             INSERT INTO app_meta (key, value) VALUES ('social_prep.enabled', '1'), ('social_prep.platforms', 'patreon,x')
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value;
             INSERT INTO app_meta (key, value) VALUES
                 ('project_options.status_catalogue', '{"version":1,"entries":[{"value":"tbd","label":"TBD","color":"#111111"},{"value":"done","label":"Done","color":"#111111"}]}'),
                 ('project_options.project_type_catalogue', '{"version":1,"entries":[{"value":"images","label":"Images","color":"#111111"}]}')
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value;"##,
        )
        .unwrap();
    db
}

fn text(text: &str) -> Given {
    Given::Text(text.to_owned())
}

/// An update that submits nothing.
fn untouched() -> Edit {
    Edit {
        title: Given::Missing,
        description: Given::Missing,
        notes: Given::Missing,
        planned_date: Given::Missing,
        planned_time: Given::Missing,
        published_date: Given::Missing,
        link: Given::Missing,
        expected_link: Given::Missing,
        platforms: None,
    }
}

fn told<T: std::fmt::Debug>(decided: Decided<T>) -> (&'static str, Vec<(&'static str, String)>) {
    let refusal = decided.expect_err("a refusal");
    (refusal.code, refusal.fields.into_iter().map(|field| (field.field, field.message)).collect())
}

fn members(db: &Db, release: i64) -> String {
    db.text(&format!(
        "SELECT group_concat(asset_id || ':' || role || ':' || sort_order, ' ') FROM (SELECT * FROM release_assets WHERE release_id = {release} ORDER BY sort_order, asset_id)"
    ))
    .unwrap_or_default()
}

fn row(db: &Db, release: i64) -> String {
    db.text(&format!(
        "SELECT json_array(title, description, notes, planned_date, planned_time, published_date, patreon_url, updated_at) FROM releases WHERE id = {release}"
    ))
    .unwrap()
}

#[test]
fn dates_and_times_are_the_calendars_own() {
    for good in ["2024-02-29", "2000-02-29", "2026-12-31", "0001-01-01"] {
        assert!(date(good), "{good}");
    }
    for bad in ["2026-02-29", "1900-02-29", "2026-13-01", "2026-00-01", "2026-01-00", "2026-04-31", "2026-1-01", "2026-01-01 ", "２026-01-01", ""] {
        assert!(!date(bad), "{bad}");
    }
    assert!(time("00:00") && time("23:59"));
    assert!(!time("24:00") && !time("12:60") && !time("1:00") && !time("12-00") && !time("12:0a"));
}

#[test]
fn an_update_writes_what_was_submitted_and_keeps_the_rest() {
    let mut db = planned();
    let edit = Edit { title: text("  Uno "), planned_date: Given::Nothing, planned_time: text("11:00"), ..untouched() };
    let done = db.write(|w| w.update_release(1, &edit)).unwrap();
    assert_eq!((done.facts.title.as_str(), done.changed, done.rescheduled, done.assets), ("Uno", true, true, 3));
    assert_eq!(done.previous, (Some("2026-05-01".to_owned()), Some("10:00".to_owned())));
    // Without a date there is no time either.
    assert!(row(&db, 1).starts_with(r#"["Uno","words","n",null,null,null,"https://a.example/1","#));
    let same = db.write(|w| w.update_release(1, &Edit { title: text("Uno"), ..untouched() })).unwrap();
    assert!(!same.changed && !same.rescheduled);
    // Nothing submitted as nothing clears; nothing at all is the empty text.
    let cleared = Edit { description: Given::Nothing, notes: Given::Other, link: text(""), ..untouched() };
    assert!(db.write(|w| w.update_release(1, &cleared)).unwrap().changed);
    assert!(row(&db, 1).starts_with(r#"["Uno","","",null,null,null,null,"#));
}

#[test]
fn everything_wrong_with_an_update_is_told_at_once_and_nothing_written() {
    let mut db = planned();
    let before = row(&db, 1);
    let edit = Edit {
        title: text(" "),
        description: text(&"d".repeat(4001)),
        notes: text(&"🦄".repeat(5001)),
        planned_date: text("2026-02-30"),
        planned_time: text("25:00"),
        published_date: Given::Other,
        link: text("ftp://a"),
        ..untouched()
    };
    let (code, fields) = told(db.write(|w| w.update_release(1, &edit)));
    assert_eq!(code, RELEASE_INVALID);
    assert_eq!(
        fields,
        [
            ("title", "Title is required."),
            ("description", "Description must be 4000 characters or fewer."),
            ("notes", "Notes must be 10000 characters or fewer."),
            ("plannedDate", "Planned date must be a valid date (YYYY-MM-DD)."),
            ("plannedTime", "Planned time must be a valid time (HH:MM)."),
            ("publishedDate", "Published date must be a valid date (YYYY-MM-DD)."),
            ("patreonUrl", "Release link must be a valid absolute HTTP or HTTPS URL."),
        ]
        .map(|(field, message)| (field, message.to_owned()))
    );
    assert_eq!(told(db.write(|w| w.update_release(99, &edit))).0, RELEASE_NOT_FOUND);
    assert_eq!(told(db.write(|w| w.update_release(3, &edit))).0, RELEASE_ARCHIVED);
    assert_eq!(told(db.write(|w| w.update_release(4, &edit))), (PARENT_ARCHIVED, vec![(PROJECT, "8".to_owned())]));
    assert_eq!(row(&db, 1), before);
}

/// The whole update depends on the link the requester saw, and tells the one
/// stored instead.
#[test]
fn an_update_from_another_link_than_the_stored_one_changes_nothing() {
    let mut db = planned();
    let before = row(&db, 1);
    let from = |expected: Given| Edit { title: text("New"), link: text("https://b.example"), expected_link: expected, ..untouched() };
    for stale in [Given::Nothing, text(""), text("https://a.example/1 "), text("https://A.example/1")] {
        assert_eq!(told(db.write(|w| w.update_release(1, &from(stale)))), (LINK_CONFLICT, vec![(LINK, "https://a.example/1".to_owned())]));
    }
    assert_eq!(told(db.write(|w| w.update_release(1, &from(Given::Other)))), (RELEASE_INVALID, vec![("general", LINK_EXPECTATION.to_owned())]));
    assert_eq!(row(&db, 1), before);
    assert!(db.write(|w| w.update_release(1, &from(text("https://a.example/1")))).unwrap().changed);
    // A blank stored link is none.
    db.conn().execute_batch("UPDATE releases SET patreon_url = '' WHERE id = 1").unwrap();
    assert!(db.write(|w| w.update_release(1, &from(Given::Nothing))).is_ok());
    // A link too long to be told is only said to be another.
    let long = format!("https://a.example/{}", "x".repeat(LINK_BYTES));
    db.conn().execute("UPDATE releases SET patreon_url = ?1 WHERE id = 1", [&long]).unwrap();
    assert_eq!(told(db.write(|w| w.update_release(1, &from(Given::Nothing)))), (LINK_CONFLICT, vec![]));
}

#[test]
fn platforms_are_chosen_from_those_configured_and_those_chosen_before() {
    let mut db = planned();
    let choose = |platforms: &[&str]| Edit { platforms: Some(platforms.iter().map(|p| (*p).to_owned()).collect()), ..untouched() };
    let chosen = |db: &Db| {
        db.text("SELECT group_concat(platform || is_selected, ' ') FROM (SELECT * FROM release_social_platforms WHERE release_id = 1 ORDER BY platform)")
            .unwrap_or_default()
    };
    for wrong in [&["bluesky"][..], &["x", "x"], &[""]] {
        assert_eq!(
            told(db.write(|w| w.update_release(1, &choose(wrong)))),
            (RELEASE_INVALID, vec![("selectedPlatforms", "Select valid configured platforms.".to_owned())])
        );
    }
    assert_eq!(db.write(|w| w.update_release(1, &choose(&["x", "patreon"]))).unwrap().platforms, ["patreon", "x"]);
    assert_eq!(db.write(|w| w.update_release(1, &choose(&["x"]))).unwrap().platforms, ["x"]);
    assert_eq!(chosen(&db), "patreon0 x1");
    // One that is no longer configured can stay chosen, but not be chosen anew.
    db.conn().execute_batch("UPDATE app_meta SET value = 'patreon' WHERE key = 'social_prep.platforms'").unwrap();
    assert!(db.write(|w| w.update_release(1, &choose(&["x", "patreon"]))).is_ok());
    assert!(db.write(|w| w.update_release(1, &choose(&["patreon"]))).is_ok());
    assert!(db.write(|w| w.update_release(1, &choose(&["x"]))).is_err());
    // A live session keeps the platform it prepares.
    db.conn()
        .execute_batch(
            "INSERT INTO social_prep_sessions (id, release_id, kind, state, expires_at) VALUES ('s', 1, 'initial', 'redeemed', '2000-01-01 00:00:00');
             UPDATE release_social_platforms SET session_id = 's' WHERE platform = 'patreon';",
        )
        .unwrap();
    let before = row(&db, 1);
    let edit = Edit { title: text("Never"), ..choose(&[]) };
    assert_eq!(
        told(db.write(|w| w.update_release(1, &edit))).1,
        [("selectedPlatforms", "Cannot deselect a platform while its preparation session is active.".to_owned())]
    );
    assert_eq!((row(&db, 1), chosen(&db).as_str()), (before, "patreon1 x0"));
}

fn schedule(date: Given, expected: (Given, Given)) -> Rescheduling {
    Rescheduling { date, time: Given::Missing, expected_date: expected.0, expected_time: expected.1 }
}

#[test]
fn a_schedule_changes_only_from_the_one_the_requester_saw() {
    let mut db = planned();
    let saw = || (text("2026-05-01"), text("10:00"));
    for (expected, conflict) in [((Given::Nothing, Given::Nothing), true), ((text("2026-05-01"), Given::Nothing), true), (saw(), false)] {
        let decided = db.write(|w| w.schedule_release(1, &schedule(text(" 2026-06-02 "), expected)));
        if conflict {
            assert_eq!(
                told(decided),
                (SCHEDULE_CONFLICT, vec![("plannedDate", "2026-05-01".to_owned()), ("plannedTime", "10:00".to_owned())])
            );
        } else {
            let done = decided.unwrap();
            assert!(done.changed && done.rescheduled);
            assert_eq!((done.facts.planned_date.as_deref(), done.facts.planned_time), (Some("2026-06-02"), None));
        }
    }
    // The same schedule again writes nothing.
    db.conn().execute_batch("UPDATE releases SET updated_at = 'before'").unwrap();
    let again = db.write(|w| w.schedule_release(1, &schedule(text("2026-06-02"), (text("2026-06-02"), text(" "))))).unwrap();
    assert!(!again.changed && again.facts.updated_at == "before");
    // And back to none.
    assert!(db.write(|w| w.schedule_release(1, &schedule(Given::Nothing, (text("2026-06-02"), Given::Nothing)))).unwrap().changed);
    assert_eq!(told(db.write(|w| w.schedule_release(1, &schedule(Given::Nothing, saw())))), (SCHEDULE_CONFLICT, vec![]));
    let wrong = Rescheduling { date: Given::Missing, time: text("1"), expected_date: text("x"), expected_time: Given::Other };
    assert_eq!(told(db.write(|w| w.schedule_release(1, &wrong))).1.len(), 4);
    let published = told(db.write(|w| w.schedule_release(2, &wrong)));
    assert_eq!(published, (RELEASE_INVALID, vec![("plannedDate", "Published releases cannot be rescheduled here.".to_owned())]));
    for (release, code) in [(3, RELEASE_ARCHIVED), (4, PARENT_ARCHIVED), (99, RELEASE_NOT_FOUND)] {
        assert_eq!(told(db.write(|w| w.schedule_release(release, &wrong))).0, code);
    }
}

#[test]
fn a_publication_and_its_projects_status_are_one_transaction() {
    let mut db = planned();
    let state = |db: &Db| {
        (db.text("SELECT COALESCE(published_date, 'none') FROM releases WHERE id = 1"), db.text("SELECT status || updated_at FROM projects WHERE id = 7").unwrap())
    };
    let untouched = (Some("none".to_owned()), "tbdbefore".to_owned());
    // Everything is checked before anything is written.
    for (on, status, field) in [
        ("2026-02-30", Given::Nothing, "publishedDate"),
        ("2026-05-02", text("gone"), "projectStatus"),
        ("2026-05-02", text("archived"), "projectStatus"),
        ("2026-05-02", Given::Other, "projectStatus"),
    ] {
        let (code, fields) = told(db.write(|w| w.publish_release(1, on, &status)));
        assert_eq!((code, fields[0].0), (RELEASE_INVALID, field));
        assert_eq!(state(&db), untouched);
    }
    // A project that could not be saved again is not saved.
    db.conn().execute_batch("UPDATE projects SET patreon_url = 'nowhere' WHERE id = 7").unwrap();
    let (_, fields) = told(db.write(|w| w.publish_release(1, "2026-05-02", &text("done"))));
    assert_eq!(fields[0].1, "The project status could not be updated: Project link must be a valid absolute HTTP or HTTPS URL.");
    assert_eq!(state(&db), untouched);
    db.conn().execute_batch("UPDATE projects SET patreon_url = NULL WHERE id = 7; INSERT INTO release_social_platforms (release_id, platform) VALUES (1, 'x')").unwrap();

    // A failure after both writes undoes both.
    let failed: Result<(), PersistenceError> = db.store.write(|w| {
        w.publish_release(1, "2026-05-02", &text("done"))?.unwrap();
        Err(PersistenceError::Conflict("after both".to_owned()))
    });
    assert!(failed.is_err());
    assert_eq!(state(&db), untouched);

    let done = db.write(|w| w.publish_release(1, "2026-05-02", &text("done"))).unwrap();
    assert_eq!((done.previous_status.as_str(), done.status_asked, done.preparable, done.assets), ("tbd", true, true, 3));
    assert_eq!((done.facts.published_date.as_deref(), done.facts.project_status.as_str()), (Some("2026-05-02"), "done"));
    let (_, fields) = told(db.write(|w| w.publish_release(1, "2026-05-02", &Given::Nothing)));
    assert_eq!(fields, [("general", "Release is already published.".to_owned())]);
    for (release, code) in [(3, RELEASE_ARCHIVED), (4, PARENT_ARCHIVED), (99, RELEASE_NOT_FOUND)] {
        assert_eq!(told(db.write(|w| w.publish_release(release, "2026-05-02", &Given::Nothing))).0, code);
    }
}

#[test]
fn an_archived_release_is_neither_archived_nor_deleted_again() {
    let mut db = planned();
    assert!(db.write(|w| w.archive_release(2)).unwrap().facts.archived_at.is_some());
    for (release, code) in [(2, RELEASE_ARCHIVED), (4, PARENT_ARCHIVED), (99, RELEASE_NOT_FOUND)] {
        assert_eq!(told(db.write(|w| w.archive_release(release))).0, code);
        assert_eq!(told(db.write(|w| w.delete_release(release))).0, code);
    }
    let gone = db.write(|w| w.delete_release(1)).unwrap();
    assert_eq!((gone.facts.title.as_str(), gone.assets), ("One", 3));
    assert_eq!((db.number("SELECT COUNT(*) FROM release_assets"), db.number("SELECT COUNT(*) FROM assets WHERE project_id = 7")), (0, 5));
}

fn member(asset: i64, role: Role, order: i64) -> Member {
    Member { asset, role, order }
}

#[test]
fn a_membership_keeps_roles_and_order_and_appends_in_the_order_named() {
    let mut db = planned();
    let named = |assets: &[i64]| assets.iter().map(|asset| member(*asset, Role::Attachment, 0)).collect::<Vec<_>>();
    // 4 is missing but was selected: named, it stays; 3 is new.
    let done = db.write(|w| w.select_assets(1, &named(&[3, 4, 2]), true)).unwrap();
    assert_eq!((done.added, done.removed, done.roles, done.changed), (1, 1, [0, 0, 0], true));
    assert_eq!(members(&db, 1), "2:primary:0 4:attachment:1 3:attachment:2");
    // Not named, it goes.
    assert_eq!(db.write(|w| w.select_assets(1, &named(&[2]), true)).unwrap().removed, 2);
    assert!(!db.write(|w| w.select_assets(1, &named(&[2]), true)).unwrap().changed);
    for (assets, code, message) in [
        (&[2, 99, 90][..], ASSET_NOT_FOUND, "99"),
        (&[90, 4], RELEASE_INVALID, "Asset 4 is currently missing and cannot be selected."),
        (&[4, 90], RELEASE_INVALID, "Asset 90 does not belong to the release's project."),
        (&[2, 1, 2], RELEASE_INVALID, "Duplicate asset IDs are not allowed."),
    ] {
        let (told_code, fields) = told(db.write(|w| w.select_assets(1, &named(assets), true)));
        assert_eq!((told_code, fields[0].1.as_str()), (code, message));
    }
    assert_eq!(members(&db, 1), "2:primary:0");
    assert_eq!(db.write(|w| w.select_assets(1, &[], true)).unwrap().removed, 1);
    for (release, code) in [(2, RELEASE_PUBLISHED), (3, RELEASE_ARCHIVED), (4, PARENT_ARCHIVED), (99, RELEASE_NOT_FOUND)] {
        assert_eq!(told(db.write(|w| w.select_assets(release, &[], true))).0, code);
    }
}

#[test]
fn a_complete_selection_states_roles_and_orders_and_keeps_what_is_missing() {
    let mut db = planned();
    let done = db.write(|w| w.select_assets(1, &[member(1, Role::Primary, 3), member(3, Role::Preview, 1)], false)).unwrap();
    assert_eq!((done.added, done.removed, done.roles), (1, 1, [1, 0, 0]));
    assert_eq!(members(&db, 1), "3:preview:1 1:primary:3 4:attachment:7");
}

#[test]
fn appended_assets_follow_every_one_the_release_has() {
    let mut db = planned();
    let done = db.write(|w| w.add_assets(1, Some(7), &[3, 2], false)).unwrap();
    assert_eq!((done.added, done.already), (1, 1));
    assert_eq!(members(&db, 1), "2:primary:0 1:preview:5 4:attachment:7 3:attachment:8");
    assert_eq!(told(db.write(|w| w.add_assets(1, Some(9), &[90], false))).0, RELEASE_NOT_FOUND, "a release of another project is told like none");
    let missing = told(db.write(|w| w.add_assets(1, Some(7), &[3, 5], false)));
    assert_eq!(missing.1[0].1, "Asset 5 is currently missing and cannot be added.");
    let again = told(db.write(|w| w.add_assets(1, None, &[3], true)));
    assert_eq!(again.1[0].1, "Asset 3 is already selected for this release.");
    assert_eq!(told(db.write(|w| w.add_assets(1, None, &[99], true))), (ASSET_NOT_FOUND, vec![(ASSET, "99".to_owned())]));
    assert_eq!(told(db.write(|w| w.add_assets(2, Some(7), &[3], false))).0, RELEASE_PUBLISHED);
}

#[test]
fn one_asset_is_removed_moved_or_given_a_role() {
    let mut db = planned();
    assert_eq!(told(db.write(|w| w.remove_asset(1, 1, true))).1[0].1, "Asset 1 is currently present and cannot be removed.");
    assert!(db.write(|w| w.remove_asset(1, 4, true)).unwrap().changed);
    assert_eq!(members(&db, 1), "2:primary:0 1:preview:5", "the others keep their orders");
    db.write(|w| w.add_assets(1, None, &[3], true)).unwrap();
    assert!(db.write(|w| w.move_asset(1, 3, true)).unwrap().changed);
    assert_eq!(members(&db, 1), "2:primary:0 3:attachment:1 1:preview:2");
    assert!(!db.write(|w| w.move_asset(1, 2, true)).unwrap().changed);
    assert!(!db.write(|w| w.move_asset(1, 1, false)).unwrap().changed);
    assert!(db.write(|w| w.move_asset(1, 2, false)).unwrap().changed);
    assert_eq!(members(&db, 1), "3:attachment:0 2:primary:1 1:preview:2");
    assert_eq!(db.write(|w| w.set_asset_role(1, 3, " PRIMARY ")).unwrap().roles, [1, 0, 0]);
    assert!(!db.write(|w| w.set_asset_role(1, 3, "primary")).unwrap().changed);
    assert_eq!(told(db.write(|w| w.set_asset_role(1, 99, "source"))).1, [("role", ROLE_MESSAGE.to_owned())], "the role is checked first");
    db.write(|w| w.remove_asset(1, 3, false)).unwrap();
    assert_eq!(members(&db, 1), "2:primary:0 1:preview:1");
    for wrong in [db.write(|w| w.remove_asset(1, 3, false)), db.write(|w| w.move_asset(1, 3, true)), db.write(|w| w.set_asset_role(1, 3, "primary"))] {
        assert_eq!(told(wrong).1[0].1, "Asset 3 is not selected for this release.");
    }
    assert_eq!(told(db.write(|w| w.remove_asset(1, 90, false))).1[0].1, "Asset 90 does not belong to the release's project.");
}

pub(crate) fn draft(title: &str) -> Draft {
    Draft {
        title: title.to_owned(),
        description: "d".to_owned(),
        notes: "n".to_owned(),
        undated: false,
        date: Some("2026-05-01".to_owned()),
        time: Some("09:30".to_owned()),
        link: None,
        platforms: None,
    }
}

#[test]
fn a_new_release_has_its_assets_and_platforms_or_is_not_made() {
    let mut db = planned();
    let count = |db: &Db| db.number("SELECT COUNT(*) FROM releases");
    let made = db.write(|w| w.create_release(7, &Draft { platforms: Some(vec!["x".to_owned()]), ..draft(" New ") }, Some(&[3, 1]))).unwrap();
    assert_eq!((made.title.as_str(), made.assets), ("New", 2));
    assert_eq!(members(&db, made.id), "3:attachment:0 1:attachment:1");
    assert_eq!(db.number(&format!("SELECT COUNT(*) FROM release_social_platforms WHERE release_id = {}", made.id)), 1);
    let undated = db.write(|w| w.create_release(7, &Draft { date: None, ..draft("x") }, None)).unwrap();
    assert_eq!(db.number(&format!("SELECT planned_time IS NULL FROM releases WHERE id = {}", undated.id)), 1);
    let before = count(&db);
    let fails = [
        (99, draft("x"), None, PROJECT_NOT_FOUND, "projectId"),
        (8, draft("x"), None, PROJECT_ARCHIVED, "projectId"),
        (7, draft(" "), Some(&[][..]), ASSET_SELECTION_INVALID, "assetIds"),
        (7, draft(" "), Some(&[99][..]), ASSET_SELECTION_INVALID, "assets"),
        (7, draft(" "), Some(&[4][..]), ASSET_SELECTION_INVALID, "assets"),
        (7, draft(" "), Some(&[3][..]), RELEASE_INVALID, "title"),
        (7, Draft { platforms: Some(vec!["x".to_owned(), "x".to_owned()]), ..draft("x") }, None, RELEASE_INVALID, "selectedPlatforms"),
    ];
    for (project, draft, assets, code, field) in fails {
        let (told_code, fields) = told(db.write(|w| w.create_release(project, &draft, assets)));
        assert_eq!((told_code, fields[0].0), (code, field));
    }
    assert_eq!(count(&db), before);
}

#[test]
fn a_categorys_release_has_its_present_assets_by_name() {
    let mut db = planned();
    let made = db.write(|w| w.create_category_release(7, 40, "2026-12-25", "08:05")).unwrap();
    assert_eq!((made.title.as_str(), made.assets), ("Art", 2));
    assert_eq!(members(&db, made.id), "3:attachment:0 1:attachment:1", "b.png before C.png, and nothing missing");
    assert_eq!(told(db.write(|w| w.create_category_release(7, 41, "2026-12-25", "08:05"))), (CATEGORY_NOT_FOUND, vec![]));
    assert_eq!(told(db.write(|w| w.create_category_release(9, 40, "2026-12-25", "08:05"))), (CATEGORY_NOT_FOUND, vec![]));
    assert_eq!(told(db.write(|w| w.create_category_release(8, 40, "2026-12-25", "08:05"))), (PROJECT_ARCHIVED, vec![]));
}
