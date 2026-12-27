//! What the pages are told of releases, against a real database.

use serde_json::{Value, json};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;
use crate::persistence::releases::tests::planned;

fn of(kind: u8, told: &[Value]) -> Vec<&Value> {
    told.iter().filter(|record| record[0] == kind).collect()
}

/// The first value of each record of `kind`.
fn ids(kind: u8, told: &[Value]) -> Vec<i64> {
    of(kind, told).iter().map(|record| record[1].as_i64().unwrap()).collect()
}

fn everything() -> ReleaseList {
    ReleaseList {
        search: None,
        projects: vec![],
        types: vec![],
        asset: None,
        schedule: Schedule::Any,
        today: "2026-05-01".to_owned(),
        include_archived: true,
        active_projects: false,
        sort: Sort::Title,
        descending: false,
        page: 1,
        size: 25,
    }
}

/// [`planned`] with the releases 5 (of project 9, due 2026-04-30), 6 (2026-05-03
/// at 08:00), 7 (2026-05-03, any time), 8 (without a date) and 9 (2027), and
/// platforms chosen for 1 and 2.
fn calendar() -> Db {
    let db = planned();
    db.conn()
        .execute_batch(
            "INSERT INTO releases (id, project_id, title, notes, planned_date, planned_time, created_at, updated_at) VALUES
                 (5, 9, 'Five_%', 'note', '2026-04-30', '', '2026-01-05', '5'), (6, 7, 'Six', '', '2026-05-03', '08:00', '2026-01-06', '6'),
                 (7, 9, 'Seven', '', '2026-05-03', NULL, '2026-01-01', '7'), (8, 7, 'Eight', '', NULL, NULL, '2026-01-08', '8'),
                 (9, 7, 'Nine', '', '2027-01-01', NULL, '2026-01-09', '9');
             INSERT INTO release_assets (release_id, asset_id) VALUES (5, 90), (6, 90);
             INSERT INTO release_social_platforms (release_id, platform, is_selected) VALUES (1, 'x', 1), (1, 'patreon', 0), (2, 'x', 1);
             INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (7, 1, 'manual');",
        )
        .unwrap();
    db
}

#[test]
fn a_list_matches_orders_and_pages() {
    let db = calendar();
    let list = |query: &ReleaseList| records(|out| db.store.browse_releases(out, query));
    let shown = |query: &ReleaseList| ids(tag::LISTED, &list(query));
    let base = everything();
    assert_eq!(shown(&base), [8, 5, 4, 9, 1, 7, 6, 3, 2]);
    assert_eq!(list(&ReleaseList { page: 9, size: 4, ..base.clone() })[0], json!([tag::TOTALS, 9, 3, 3, 1]), "a page beyond the last is the last");
    assert_eq!(shown(&ReleaseList { include_archived: false, active_projects: true, ..base.clone() }), [8, 5, 9, 1, 7, 6, 2]);
    assert_eq!(shown(&ReleaseList { projects: vec![9, 8], ..base.clone() }), [5, 4, 7]);
    assert_eq!(shown(&ReleaseList { types: vec!["other".to_owned()], ..base.clone() }), [0i64; 0]);
    // Only an asset of the release's own project counts.
    assert_eq!(shown(&ReleaseList { asset: Some(90), ..base.clone() }), [5]);
    // A search is of the text itself, of the release or its project.
    assert_eq!(shown(&ReleaseList { search: Some("_%".to_owned()), ..base.clone() }), [5]);
    assert_eq!(shown(&ReleaseList { search: Some("seven".to_owned()), ..base.clone() }), [8, 9, 1, 7, 6, 3, 2]);
    for (schedule, expected) in
        [(Schedule::Overdue, vec![5]), (Schedule::Today, vec![1]), (Schedule::Upcoming, vec![9, 7, 6]), (Schedule::Unscheduled, vec![8])]
    {
        assert_eq!(shown(&ReleaseList { schedule, ..base.clone() }), expected, "{schedule:?}");
    }
    assert_eq!(shown(&ReleaseList { sort: Sort::Planned, ..base.clone() }), [2, 5, 1, 6, 7, 9, 4, 3, 8]);
    let told = list(&ReleaseList { search: Some("One".to_owned()), ..base });
    assert_eq!((&told[1][14], &told[1][17], &told[1][18]), (&json!("Seven"), &json!(3), &json!(1)), "its project's title, its assets, those missing");
    assert_eq!(of(social_prep::tag::PLATFORM, &told).iter().map(|row| (&row[2], &row[3])).collect::<Vec<_>>(), [(&json!("patreon"), &json!(0)), (&json!("x"), &json!(1))]);
}

#[test]
fn one_release_is_told_with_everything_its_page_shows() {
    let db = calendar();
    let told = records(|out| db.store.browse_release(out, 1, true));
    let kinds: Vec<u64> = told.iter().map(|record| record[0].as_u64().unwrap()).collect();
    assert_eq!(kinds, [17, 2, 132, 132, 152, 152, 152, 3]);
    assert_eq!(ids(tag::MEMBER, &told), [1, 1, 1]);
    assert_eq!(told[4][2], json!(2), "in the release's own order");
    assert_eq!(records(|out| db.store.browse_release(out, 1, false)).len(), 4);
    assert_eq!(records(|out| db.store.browse_release(out, 99, true)), Vec::<Value>::new());
}

#[test]
fn a_projects_releases_are_told_with_their_assets() {
    let db = calendar();
    let told = records(|out| db.store.browse_project_releases(out, 7, 2, 3));
    assert_eq!(told[0], json!([tag::TOTALS, 6, 1]), "all of them, and one missing asset still needed");
    assert_eq!((ids(tag::ACTIVE, &told), ids(tag::LISTED, &told)), (vec![1, 6], vec![1, 2, 3]));
    assert_eq!(ids(tag::MEMBER, &told), [1, 1, 1]);
    assert_eq!(ids(social_prep::tag::PLATFORM, &told), [1, 1, 2]);
    let recent = records(|out| db.store.browse_recent_releases(out, &[9, 7]));
    assert_eq!(ids(tag::LISTED, &recent).len(), 5 + 2, "five of each at most");
    let targets = records(|out| db.store.browse_targets(out, 7));
    assert_eq!(ids(tag::TARGET, &targets), [8, 9, 1, 6]);
    assert_eq!(records(|out| db.store.browse_asset_states(out, &[90, 4, 99])), [json!([tag::STATE, 4, 7, 0]), json!([tag::STATE, 90, 9, 1])]);
}

#[test]
fn the_calendar_shows_each_release_on_its_day() {
    let db = calendar();
    let month = |from: &str, until: &str, projects: &[i64], types: &[String]| records(|out| db.store.browse_calendar(out, from, until, projects, types));
    let may = month("2026-05-01", "2026-06-01", &[], &[]);
    assert_eq!(ids(tag::LISTED, &may), [1, 6, 7], "with a time before without, archived projects included");
    let april = month("2026-04-01", "2026-05-01", &[], &[]);
    assert_eq!(ids(tag::LISTED, &april), [2, 5], "a published one on the day it was published");
    assert_eq!(ids(tag::COVER, &april), [7], "one image a project, however many releases");
    assert_eq!(ids(social_prep::tag::PLATFORM, &april), [2]);
    assert_eq!(ids(tag::LISTED, &month("2026-05-01", "2026-06-01", &[9], &["images".to_owned()])), [7]);
}

fn days() -> Days {
    Days {
        today: "2026-05-01".to_owned(),
        week_end: "2026-05-08".to_owned(),
        tomorrow: "2026-05-02".to_owned(),
        strip: ("2026-04-27".to_owned(), "2026-05-11".to_owned()),
        later: 5,
        undated: 10,
        published: 4,
        open_days: 3,
        projects: 1,
        retained: vec![9, 2, 4],
    }
}

#[test]
fn the_dashboard_is_one_snapshot_of_everything_due() {
    let db = calendar();
    let told = records(|out| db.store.browse_release_dashboard(out, &days()));
    assert_eq!(told[0], json!([tag::TOTALS, 1, 1, 2, 1, 1]));
    let listed: Vec<(i64, &str)> = of(tag::LISTED, &told).iter().map(|row| (row[1].as_i64().unwrap(), row[19].as_str().unwrap())).collect();
    assert_eq!(
        listed,
        [(5, "overdue"), (1, "today"), (6, "next7"), (7, "next7"), (9, "later"), (8, "undated"), (2, "published"), (9, "retained")],
        "of those retained only what is still due"
    );
    assert_eq!(
        of(tag::DAY, &told),
        [&json!([154, "2026-04-30", 1, 0, 0]), &json!([154, "2026-05-01", 0, 1, 0]), &json!([154, "2026-05-03", 0, 2, 0])]
    );
    assert_eq!(of(tag::OPEN_DAY, &told).iter().map(|row| row[1].as_str().unwrap()).collect::<Vec<_>>(), ["2026-05-02", "2026-05-04", "2026-05-05"]);
    // Every project told of has its summary and what is next of it.
    assert_eq!(ids(browsing::tag::SUMMARY, &told), [7, 9]);
    assert_eq!(of(tag::NEXT, &told), [&json!([156, 7, 1, "One", "2026-05-01", "10:00", 1, "2026-04-02"]), &json!([156, 9, 5, "Five_%", "2026-04-30", null, 0, null])]);
    // Only what is due later is cut off.
    let cut = records(|out| db.store.browse_release_dashboard(out, &Days { later: 0, undated: 0, published: 0, retained: vec![], ..days() }));
    assert_eq!(ids(tag::LISTED, &cut), [5, 1, 6, 7]);
    assert_eq!(cut[0], told[0], "but the totals tell all");
}

/// A month with more than any page holds is told whole, page by page; one
/// larger than a read may hold is refused, never cut.
#[test]
fn a_calendar_of_any_size_is_whole_or_refused() {
    let db = calendar();
    let conn = db.conn();
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 9000)
         INSERT INTO releases (project_id, title, notes, planned_date) SELECT 7, 'r' || i, printf('%.*c', 2000, 'n'), '2026-08-01' FROM n;",
    )
    .unwrap();
    let whole = records(|out| db.store.browse_calendar(out, "2026-08-01", "2026-09-01", &[], &[]));
    assert_eq!(ids(tag::LISTED, &whole).len(), 9000);
    conn.execute_batch("UPDATE releases SET notes = printf('%.*c', 4000, 'n') WHERE planned_date = '2026-08-01'").unwrap();
    let stopping = std::sync::atomic::AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    assert!(matches!(db.store.browse_calendar(&mut out, "2026-08-01", "2026-09-01", &[], &[]), Err(Halt::TooLarge)));
}
