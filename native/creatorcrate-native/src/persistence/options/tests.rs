use super::*;
use crate::persistence::category::ledger::{Capability, Fingerprint};
use crate::persistence::creation::tests::{Db, OWNER};
use crate::persistence::creation::{Admission, Completion, Entity, Kind, Resolved, Settled};
use crate::persistence::tests::GENERATION;

const STATUS: Catalogue = Catalogue::Status;

/// The statuses `draft`, `live` and `archived`; both projects are `draft`.
fn db() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            r##"UPDATE app_meta SET value = '{"version":1,"entries":[{"value":"draft","label":"Draft","color":"#111111"},{"value":"live","label":"Live","color":"#222222"},{"value":"archived","label":"Archived","color":"#333333"}]}'
                 WHERE key = 'project_options.status_catalogue';
               UPDATE projects SET status = 'draft' WHERE id IN (7, 9);"##,
        )
        .unwrap();
    db
}

fn document_of(db: &Db) -> String {
    db.text("SELECT value FROM app_meta WHERE key = 'project_options.status_catalogue'").unwrap()
}

fn messages(refusal: &Refusal) -> Vec<(&str, &str)> {
    refusal.fields.iter().map(|field| (field.field, field.message.as_str())).collect()
}

#[test]
fn an_option_is_appended_as_the_application_serializes_it() {
    let mut db = db();
    let added = db.write(|w| w.add_option(STATUS, "  In \"Review\" é ", " #22d3ee ")).unwrap();
    assert_eq!((added.value.as_str(), added.label.as_str(), added.color.as_str()), ("in-review-e", "In \"Review\" é", "#22D3EE"));
    assert!(document_of(&db).ends_with(r##"{"value":"in-review-e","label":"In \"Review\" é","color":"#22D3EE"}]}"##));
    assert!(document_of(&db).starts_with(r##"{"version":1,"entries":[{"value":"draft","label":"Draft","color":"#111111"},"##));
}

#[test]
fn a_name_or_colour_that_cannot_be_an_option_is_refused_with_its_message() {
    let mut db = db();
    let before = document_of(&db);
    let long = "a".repeat(101);
    for (name, color, code, expected) in [
        ("", "#111111", INVALID, vec![("name", "Name must produce a valid option value.")]),
        ("日本", "red", INVALID, vec![("name", "Name must produce a valid option value."), ("color", COLOR_MESSAGE)]),
        ("ALL", "#111111", INVALID, vec![("name", "The value \"all\" is reserved.")]),
        ("Archived", "#111111", INVALID, vec![("name", "The value \"archived\" is reserved.")]),
        (long.as_str(), "#111111", INVALID, vec![("name", "Name must be 100 characters or fewer.")]),
        ("draft", "#111111", NAME_TAKEN, vec![("name", "An option with value \"draft\" already exists.")]),
        // Another value, but the same name to a reader.
        ("LiVE", "#111111", NAME_TAKEN, vec![("name", "An option named \"LiVE\" already exists.")]),
    ] {
        let refusal = db.write(|w| w.add_option(STATUS, name, color)).unwrap_err();
        assert_eq!((refusal.code, messages(&refusal)), (code, expected), "{name:?}");
    }
    // Only a status is reserved for archiving.
    assert!(db.write(|w| w.add_option(Catalogue::ProjectType, "Archived", "#111111")).is_ok());
    assert_eq!(document_of(&db), before);
}

#[test]
fn colours_and_order_change_only_what_they_name() {
    let mut db = db();
    assert_eq!(db.write(|w| w.recolor_option(STATUS, "live", "#abcdef")).unwrap().color, "#ABCDEF");
    assert_eq!(db.write(|w| w.recolor_option(STATUS, "gone", "#abcdef")).unwrap_err().code, NOT_FOUND);
    assert_eq!(db.write(|w| w.recolor_option(STATUS, "live", "#abc")).unwrap_err().fields[0].field, "color");
    let order = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
    assert_eq!(db.write(|w| w.reorder_options(STATUS, &order(&["archived", "draft", "live"]))), Ok(3));
    let values: Vec<_> = entries(&db.conn(), STATUS).unwrap().into_iter().map(|entry| (entry.value, entry.color)).collect();
    let expected = [("archived", "#333333"), ("draft", "#111111"), ("live", "#ABCDEF")];
    assert_eq!(values, expected.map(|(value, color)| (value.to_owned(), color.to_owned())));
    for wrong in [&["draft", "live"][..], &["draft", "live", "live"], &["draft", "live", "gone"]] {
        assert_eq!(db.write(|w| w.reorder_options(STATUS, &order(wrong))).unwrap_err().fields[0].field, "orderedValues");
    }
}

#[test]
fn an_option_in_use_is_deleted_only_with_a_replacement_and_its_projects_move() {
    let mut db = db();
    let mut delete = |value: &str, replacement: Option<&str>| db.write(|w| w.delete_option(STATUS, value, replacement));
    assert_eq!(delete("draft", None).unwrap_err().code, REPLACEMENT_REQUIRED);
    for wrong in ["draft", "gone", "archived", "Not A Value"] {
        assert_eq!(delete("draft", Some(wrong)).unwrap_err().code, REPLACEMENT_INVALID, "{wrong}");
    }
    assert_eq!(delete("live", Some("draft")).unwrap_err().code, REPLACEMENT_UNEXPECTED);
    assert_eq!(delete("gone", None).unwrap_err().code, NOT_FOUND);
    assert_eq!(delete("Not A Value", None).unwrap_err().code, INVALID);
    assert_eq!(delete("draft", Some("live")), Ok(2));
    assert_eq!(db.number("SELECT COUNT(*) FROM projects WHERE status = 'live'"), 2);
    assert!(!document_of(&db).contains("draft"));
}

#[test]
fn a_saved_default_naming_an_option_refuses_its_deletion() {
    for (sql, blocked) in [
        ("INSERT INTO app_meta (key, value) VALUES ('page_defaults.new_project.status', 'live')", true),
        // One value there: a list is not that value.
        ("INSERT INTO app_meta (key, value) VALUES ('page_defaults.new_project.status', '[\"live\"]')", false),
        ("INSERT INTO app_meta (key, value) VALUES ('page_defaults.projects.status', 'live')", true),
        ("INSERT INTO app_meta (key, value) VALUES ('page_defaults.projects.status', ' [\"draft\",\"live\"]')", true),
        ("INSERT INTO app_meta (key, value) VALUES ('page_defaults.projects.status', '[\"alive\"')", false),
        ("INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (7, 'projects', 'status', '[\"live\"]')", true),
        ("INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (7, 'projects', 'projectType', '[\"live\"]')", false),
    ] {
        let mut db = db();
        db.conn().execute_batch("DELETE FROM app_meta WHERE key LIKE 'page_defaults.%'").unwrap();
        db.conn().execute_batch(sql).unwrap();
        let deleted = db.write(|w| w.delete_option(STATUS, "live", None));
        assert_eq!(deleted.err().map(|refusal| refusal.code), blocked.then_some(DEFAULT_REFERENCED), "{sql}");
    }
}

#[test]
fn a_catalogue_that_cannot_be_used_is_kept_and_only_a_keyed_creation_stays_retryable() {
    let mut db = db();
    let huge = format!(r#"{{"version":1,"entries":[{}]}}"#, " ".repeat(DOCUMENT_BYTES));
    for broken in ["not json", r#"{"version":2,"entries":[]}"#, huge.as_str()] {
        db.conn().execute("UPDATE app_meta SET value = ?1 WHERE key = 'project_options.status_catalogue'", [broken]).unwrap();
        assert!(matches!(db.store.write(|w| w.add_option(STATUS, "New", "#111111")), Err(PersistenceError::Conflict(_))));
        assert_eq!(db.write(|w| w.delete_option(STATUS, "draft", None)).unwrap_err().code, DOCUMENT_INVALID);
        assert_eq!(db.write(|w| w.recolor_option(STATUS, "draft", "#111111")).unwrap_err().code, DOCUMENT_INVALID);
        assert_eq!(db.write(|w| w.reorder_options(STATUS, &[])).unwrap_err().code, DOCUMENT_INVALID);
        assert_eq!(document_of(&db), broken);
    }
    db.conn().execute("DELETE FROM app_meta WHERE key = 'project_options.status_catalogue'", []).unwrap();
    assert_eq!(db.write(|w| w.reorder_options(STATUS, &[])).unwrap_err().code, DOCUMENT_MISSING);
}

/// The largest document fits what a decision reserves for it: the shortest
/// entries there can be, as many as it holds.
#[test]
fn the_largest_catalogue_fits_its_reservation() {
    let letters: Vec<char> = "abcdefghijklmnopqrstuvwxyz0123456789".chars().collect();
    let mut entries = Vec::new();
    'filling: for a in &letters {
        for b in &letters {
            for c in &letters {
                let value: String = [a, b, c].into_iter().collect();
                if value == "all" {
                    continue;
                }
                entries.push(OptionEntry { label: value.clone(), value, color: "#111111".to_owned() });
                if 51 * entries.len() > DOCUMENT_BYTES {
                    break 'filling;
                }
            }
        }
    }
    while document(&entries).len() > DOCUMENT_BYTES {
        entries.pop();
    }
    let text = document(&entries);
    assert!(text.len() > DOCUMENT_BYTES * 9 / 10 && entries.len() > 2000);
    let mut db = db();
    db.conn().execute("UPDATE app_meta SET value = ?1 WHERE key = 'project_options.status_catalogue'", [&text]).unwrap();
    let (order, peak) = crate::allocations::measure_charged(|| db.write(|w| w.recolor_option(STATUS, "aab", "#222222")));
    assert!(order.is_ok());
    assert!(peak <= WORKING_BYTES, "{peak} of {WORKING_BYTES} bytes");
}

#[test]
fn a_keyed_option_replays_while_it_is_listed_and_is_deleted_once_it_is_not() {
    let mut db = db();
    let id = "d".repeat(32);
    let kind = Kind::ProjectOption(STATUS);
    db.issue(&id, OWNER, kind, GENERATION, 1_000_000);
    let claims = Claims::new(kind, &id, GENERATION, OWNER, crate::persistence::now_ms() + 1_000_000, Capability::Deliver).unwrap();
    let fingerprint = Fingerprint::new(1, &"a".repeat(64)).unwrap();
    let deliver = |db: &mut Db| {
        if let Admission::Settled(settled) = db.write(|w| w.admit_keyed_creation(&claims, &fingerprint)) {
            return Completion::Settled(settled);
        }
        db.write(|w| {
            w.complete_keyed_creation(&claims, &fingerprint, |w| {
                Ok(match w.add_option(STATUS, "Review", "#123456")? {
                    Ok(option) => {
                        let id = w.record_created_option(STATUS, &option.value, &claims)?;
                        Ok((Entity::ProjectOption(option), id))
                    }
                    Err(refusal) => Err(refusal),
                })
            })
        })
    };
    assert!(matches!(deliver(&mut db), Completion::Committed(Entity::ProjectOption(_))));
    // A replay shows the option as it is now.
    db.write(|w| w.recolor_option(STATUS, "review", "#654321")).unwrap();
    let Completion::Settled(Settled::Terminal(receipt)) = deliver(&mut db) else { panic!("no receipt") };
    let Some(Resolved::Available(Entity::ProjectOption(option))) = receipt.result else { panic!("not available") };
    assert_eq!((option.value.as_str(), option.color.as_str()), ("review", "#654321"));
    // Deleted, and added again under the same name: not the original.
    db.write(|w| w.delete_option(STATUS, "review", None)).unwrap();
    db.write(|w| w.add_option(STATUS, "Review", "#123456")).unwrap();
    let Completion::Settled(Settled::Terminal(receipt)) = deliver(&mut db) else { panic!("no receipt") };
    assert_eq!(receipt.result, Some(Resolved::Deleted));
}
