use std::path::Path;

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::tests::GENERATION;

/// Whether adoption is done in the database at `path`, of `generation`.
pub(crate) fn adopted_in(path: &Path, generation: &str) -> bool {
    Store::open_reader(path, generation).unwrap().ownership_adopted().unwrap()
}

pub(crate) fn adopted(path: &Path) -> bool {
    adopted_in(path, GENERATION)
}

const TOKEN: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

/// Has adoption done with the projects there are, as a serving session's own
/// is before the application asks for its scans.
pub(crate) fn finish_adoption(db: &Db) {
    db.conn()
        .execute(
            "INSERT OR REPLACE INTO app_meta (key, value) VALUES ('project_ownership.adoption.v1', ?1)",
            [r#"{"version":1,"phase":"completed","cursor":0,"upperBound":0,"counts":{"bound":0,"adopted":0,"completed":0,"notRequired":0,"retryable":0,"recoveryRequired":0},"updatedAt":"2026-01-01T00:00:00.000Z"}"#],
        )
        .unwrap();
}

/// What the page tells of a project, from its records alone: each state of its
/// row and of adoption.
#[test]
fn the_hint_is_the_records_alone() {
    let db = Db::new();
    let conn = db.conn();
    let hint = || db.store.ownership_subject(7).unwrap().unwrap().hint();
    let note = |status: Option<&str>| {
        conn.execute("DELETE FROM app_meta WHERE key = 'project_ownership.adoption.v1.project.7'", []).unwrap();
        if let Some(status) = status {
            conn.execute(
                "INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.7', json_object('version', 1, 'status', ?1, 'reason', 'a-reason'))",
                [status],
            )
            .unwrap();
        }
    };
    assert_eq!(hint(), None, "a project without a directory needs none");
    conn.execute("UPDATE projects SET project_dir = '000007-p' WHERE id = 7", []).unwrap();
    assert_eq!(hint(), Some("unavailable"), "adoption has not come to it");
    finish_adoption(&db);
    assert_eq!(hint(), Some("attention"), "nor will it");
    for (state, expected) in [("pending", Some("unavailable")), ("bound", None)] {
        conn.execute("INSERT OR REPLACE INTO project_directory_ownership VALUES (7, ?1, ?2)", [TOKEN, state]).unwrap();
        assert_eq!(hint(), expected, "{state}");
        note(Some("recovery-required"));
        assert_eq!(hint(), Some("attention"), "{state}");
        note(Some("retryable"));
        assert_eq!(hint(), Some("unavailable"), "{state}");
        note(Some("anything"));
        assert_eq!(hint(), Some("unavailable"), "{state}: what cannot be trusted is looked at again");
        note(None);
    }
    assert_eq!(db.store.ownership_subject(7_000).unwrap(), None);
}

/// Each step changes exactly the row it is about, and recognizes its own
/// effect when it is attempted again.
#[test]
fn a_row_changes_only_as_the_step_expects_it() {
    let mut db = Db::new();
    assert_eq!(db.write(|w| w.keep_pending(7, TOKEN)), Pending::Kept);
    assert_eq!(db.write(|w| w.keep_pending(7, TOKEN)), Pending::Kept);
    assert_eq!(db.write(|w| w.keep_pending(7, &TOKEN.replace('a', "b"))), Pending::Changed);
    assert_eq!(db.write(|w| w.keep_pending(9, TOKEN)), Pending::Taken);
    assert_eq!(db.write(|w| w.keep_pending(7_000, &TOKEN.replace('a', "c"))), Pending::Changed, "it is gone");
    assert!(!db.write(|w| w.bind_pending(7, &TOKEN.replace('a', "b"))));
    assert!(db.write(|w| w.bind_pending(7, TOKEN)) && db.write(|w| w.bind_pending(7, TOKEN)));
    db.write(|w| w.drop_pending(7, TOKEN));
    assert!(db.write(|w| w.is_bound(7, TOKEN)), "what is bound is not dropped");
    assert_eq!(db.write(|w| w.keep_pending(7, TOKEN)), Pending::Changed);
}

/// A step the pass is already past changes nothing, as one attempted again
/// after a commit that was not confirmed.
#[test]
fn a_step_of_the_pass_counts_once() {
    let mut db = Db::new();
    db.write(|w| w.begin_ownership());
    let step = |db: &mut Db| db.write(|w| w.settle_adoption(Sweep::Pass, 7, None, Outcome::RecoveryRequired("manifest-missing")));
    assert!(step(&mut db) && step(&mut db));
    let progress = db.store.ownership_progress(Lifecycle::Adoption).unwrap().unwrap();
    assert_eq!((progress.running, progress.cursor, progress.upper, progress.counts[5]), (true, 7, 9, 1));
    assert_eq!(db.number("SELECT count(*) FROM application_logs"), 1);
    // A binding that can no longer be completed records nothing.
    assert!(!db.write(|w| w.settle_adoption(Sweep::Pass, 8, Some(TOKEN), Outcome::Adopted)));
    assert_eq!(db.store.ownership_progress(Lifecycle::Adoption).unwrap().unwrap(), progress);
    let cleaned = Cleaned { removed: 1, ..Cleaned::default() };
    db.write(|w| w.settle_cleanup(Sweep::Pass, 7, &cleaned));
    db.write(|w| w.settle_cleanup(Sweep::Pass, 7, &cleaned));
    assert_eq!(db.store.ownership_progress(Lifecycle::Cleanup).unwrap().unwrap().counts[0], 1);
}

/// What is looked at again is found in the order of the ids, a page at a time;
/// the notes of projects that are gone are forgotten.
#[test]
fn projects_are_revisited_in_order_and_gone_ones_forgotten() {
    let mut db = Db::new();
    db.write(|w| w.begin_ownership());
    let conn = db.conn();
    for id in 100..400 {
        conn.execute("INSERT INTO projects (id, title, slug, status, project_type) VALUES (?1, 't', 's' || ?1, 'tbd', 'images')", [id]).unwrap();
        let status = if id % 3 == 0 { "retryable" } else { "recovery-required" };
        conn.execute(
            "INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.' || ?1, json_object('version', 1, 'status', ?2, 'reason', 'r'))",
            params![id, status],
        )
        .unwrap();
    }
    // A token left pending counts, unless an operator has to decide.
    conn.execute("INSERT INTO project_directory_ownership VALUES (7, ?1, 'pending')", [TOKEN]).unwrap();
    conn.execute("INSERT INTO project_directory_ownership VALUES (100, ?1, 'pending')", [TOKEN.replace('a', "b")]).unwrap();
    let mut all = Vec::new();
    loop {
        let mut page = [0; 64];
        let count = db.store.revisited_projects(Lifecycle::Adoption, all.last().copied().unwrap_or(0), &mut page).unwrap();
        all.extend_from_slice(&page[..count]);
        if count < page.len() {
            break;
        }
    }
    assert_eq!(all, std::iter::once(7).chain((100..400).filter(|id| id % 3 == 0)).collect::<Vec<i64>>());
    conn.execute("DELETE FROM projects WHERE id >= 101", []).unwrap();
    db.write(|w| w.begin_ownership());
    assert_eq!(db.number("SELECT count(*) FROM app_meta WHERE key GLOB 'project_ownership.adoption.v1.project.*'"), 1);
}
