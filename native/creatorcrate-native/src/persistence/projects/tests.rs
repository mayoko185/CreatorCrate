use super::*;
use crate::persistence::creation::tests::Db;

fn id(digit: char) -> OperationId {
    OperationId::parse(&std::iter::repeat_n(digit, 32).collect::<String>()).unwrap()
}

fn fields(title: &str) -> Fields {
    Fields { title: title.to_owned(), ..Fields::default() }
}

const LABEL: &str = "projects";

/// The id is SQLite's own to give: not one above those in use, and never given
/// twice, though no connection ever sees the project it is reserved with.
#[test]
fn an_id_is_reserved_without_a_project() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type) VALUES (40, 'x', 'x', 'tbd', 'images');
             DELETE FROM projects WHERE id = 40;
             CREATE TABLE seen (n); CREATE TRIGGER noted AFTER INSERT ON application_logs BEGIN INSERT INTO seen SELECT count(*) FROM projects; END;",
        )
        .unwrap();
    let (highest, before) = (db.number("SELECT max(id) FROM projects"), db.number("SELECT count(*) FROM projects"));
    let first = db.write(|w| w.begin_project(&id('1'), ".a", &"1".repeat(64), &fields("One"))).unwrap();
    let second = db.write(|w| w.begin_project(&id('2'), ".b", &"2".repeat(64), &fields("One"))).unwrap();
    assert_eq!((highest, first.project, second.project), (9, 41, 42));
    assert_eq!(first.directory, "000041-one");
    assert_eq!(db.number("SELECT count(*) FROM projects"), before);
    // The same operation again has the id it had.
    assert_eq!(db.write(|w| w.begin_project(&id('1'), ".a", &"1".repeat(64), &fields("One"))).unwrap(), first);

    // They end in another order than they began, and the title is only one's.
    let two = db.write(|w| w.finish_project(&id('2'), &second, &"2".repeat(64), &fields("One"))).unwrap();
    assert_eq!((two.id, two.directory.as_deref()), (42, Some("000042-one")));
    let refused = db.write(|w| w.finish_project(&id('1'), &first, &"1".repeat(64), &fields("One"))).unwrap_err();
    assert_eq!(refused, Refusal::field(INVALID, "title", TITLE_TAKEN));
    assert_eq!(db.write(|w| w.finish_project(&id('2'), &second, &"2".repeat(64), &fields("One"))).unwrap(), two, "done once");
    db.write(|w| w.settle_project(&id('1'), ItemState::NotApplied, COMPENSATED, None));
    let third = db.write(|w| w.begin_project(&id('3'), ".c", &"3".repeat(64), &fields("Three"))).unwrap();
    assert_eq!(third.project, 43);
    // A longer id is not cut.
    db.conn().execute_batch("UPDATE sqlite_sequence SET seq = 1234567 WHERE name = 'projects'").unwrap();
    assert_eq!(db.write(|w| w.begin_project(&id('4'), ".d", &"4".repeat(64), &fields("Four"))).unwrap().directory, "1234568-four");
}

/// The categories are those that were enabled as the creation began.
#[test]
fn defaults_that_change_meanwhile_change_nothing_of_the_new_project() {
    let mut db = Db::new();
    let token = "1".repeat(64);
    let reserved = db.write(|w| w.begin_project(&id('1'), ".a", &token, &fields("One"))).unwrap();
    assert!(!reserved.categories.is_empty());
    db.conn().execute_batch("DELETE FROM asset_category_defaults; INSERT INTO asset_category_defaults (display_name, directory_slug, display_order, enabled) VALUES ('L', 'late', 0, 1)").unwrap();
    let project = db.write(|w| w.finish_project(&id('1'), &reserved, &token, &fields("One"))).unwrap();
    let copied = db.text(&format!("SELECT group_concat(directory_slug) FROM (SELECT * FROM project_asset_categories WHERE project_id = {} ORDER BY display_order)", project.id));
    assert_eq!(copied.unwrap(), reserved.categories.iter().map(|(_, slug)| slug.as_str()).collect::<Vec<_>>().join(","));

    // More of them than one project is made with, or one no directory can be
    // made for, are refused before anything is reserved.
    let before = db.number("SELECT seq FROM sqlite_sequence WHERE name = 'projects'");
    for (slug, why) in [("con", "slug"), ("../x", "slug")] {
        db.conn().execute("UPDATE asset_category_defaults SET directory_slug = ?1", [slug]).unwrap();
        let error = db.store.write(|w| w.begin_project(&id('2'), ".b", &token, &fields("Two"))).unwrap_err();
        assert!(error.to_string().contains(why), "{error}");
    }
    db.conn().execute("UPDATE asset_category_defaults SET directory_slug = 'ok', display_name = ?1", ["x".repeat(CATEGORY_BYTES)]).unwrap();
    assert!(db.store.write(|w| w.begin_project(&id('2'), ".b", &token, &fields("Two"))).unwrap_err().to_string().contains("more than"));
    assert_eq!(db.number("SELECT seq FROM sqlite_sequence WHERE name = 'projects'"), before);
}

/// Two names that storage may take for one are one here.
#[test]
fn a_directory_moves_to_no_name_that_is_recorded_however_it_is_written() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "UPDATE projects SET project_dir = '000007-p' WHERE id = 7;
             INSERT INTO project_directory_ownership (project_id, token, state) VALUES (7, printf('%064d', 7), 'bound');
             UPDATE projects SET project_dir = '000007-ÉTÉ' WHERE id = 9;",
        )
        .unwrap();
    let from = Recorded { project: 7, directory: Some("000007-p".to_owned()), owner: Some((format!("{:064}", 7), true)) };
    for (to, taken) in [("000007-été", true), ("000007-ete", false)] {
        let begun = db.write(|w| w.begin_relocation(&id(if taken { '1' } else { '2' }), &from, to, LABEL));
        assert_eq!(begun.err().map(|refusal| refusal.code), taken.then_some(DESTINATION_EXISTS), "{to}");
    }
    // One operation of a project's directory at a time.
    assert_eq!(db.write(|w| w.begin_relocation(&id('3'), &from, "000007-z", LABEL)).unwrap_err().code, RECOVERY_PENDING);
    db.write(|w| w.settle_project(&id('2'), ItemState::NotApplied, COMPENSATED, None));
    let stale = Recorded { directory: Some("000007-old".to_owned()), ..from };
    assert_eq!(db.write(|w| w.begin_deletion(&id('4'), &stale, ".q", LABEL)).unwrap_err().code, CHANGED);
}
