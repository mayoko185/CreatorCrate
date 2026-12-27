//! The release signatures, against a real database.

use super::*;
use crate::persistence::creation::tests::Db;

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn stored(db: &Db) -> Option<String> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{SIGNATURES_KEY}'"))
}

fn store(db: &Db, document: &str) {
    db.conn()
        .execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![SIGNATURES_KEY, document])
        .unwrap();
}

fn two() -> String {
    format!(r#"{{"version":1,"entries":[{{"id":"{A}","name":"One","body":"1\n\"é\"\u0001"}},{{"id":"{B}","name":"Two","body":""}}],"defaultId":"{A}"}}"#)
}

fn change(db: &mut Db, change: &Change) -> Decided<Option<Signature>> {
    match db.write(|w| w.change_signatures(change, 1 << 20)) {
        Attempt::Decided(decided) => decided,
        Attempt::Outgrown => panic!("outgrown"),
    }
}

fn wrong(decided: Decided<Option<Signature>>) -> (&'static str, String) {
    let field = decided.expect_err("a refusal").fields.remove(0);
    (field.field, field.message)
}

fn id(id: &str) -> String {
    id.to_owned()
}

#[test]
fn the_document_is_written_as_the_application_writes_it() {
    let mut db = Db::new();
    assert_eq!(stored(&db), None);
    let added = change(&mut db, &Change::Add { name: "  First ".to_owned(), body: " b\t".to_owned() }).unwrap().unwrap();
    assert!(identity(&added.id) && added.id.as_bytes()[14] == b'4');
    let expected = format!(r#"{{"version":1,"entries":[{{"id":"{}","name":"First","body":" b\t"}}],"defaultId":null}}"#, added.id);
    assert_eq!(stored(&db), Some(expected));
    // One the application wrote is read and written again as it was.
    store(&db, &two());
    change(&mut db, &Change::Reorder { ids: vec![id(A), id(B)] }).unwrap();
    assert_eq!(stored(&db), Some(two()));
}

#[test]
fn signatures_are_edited_ordered_chosen_and_deleted() {
    let mut db = Db::new();
    store(&db, &two());
    change(&mut db, &Change::Edit { id: id(B), name: " Zwei ".to_owned(), body: "x".to_owned() }).unwrap();
    change(&mut db, &Change::Reorder { ids: vec![id(B), id(A)] }).unwrap();
    change(&mut db, &Change::Choose { id: Some(id(B)) }).unwrap();
    let names = |db: &Db| db.text(&format!("SELECT group_concat(json_extract(e.value, '$.name')) || ':' || COALESCE(json_extract(m.value, '$.defaultId'), '-') FROM app_meta m, json_each(m.value, '$.entries') e WHERE m.key = '{SIGNATURES_KEY}'"));
    assert_eq!(names(&db), Some(format!("Zwei,One:{B}")));
    change(&mut db, &Change::Delete { id: id(B) }).unwrap();
    assert_eq!(names(&db).as_deref(), Some("One:-"), "with the default goes the default");
    change(&mut db, &Change::Choose { id: None }).unwrap();
}

#[test]
fn what_cannot_be_changed_changes_nothing() {
    let mut db = Db::new();
    store(&db, &two());
    let text = |text: &str| text.to_owned();
    let refusals = [
        (Change::Add { name: text(" "), body: text("") }, "name", "Name must be 1 to 100 characters."),
        (Change::Add { name: "🦄".repeat(51), body: text("") }, "name", "Name must be 1 to 100 characters."),
        (Change::Add { name: text("x"), body: "b".repeat(4001) }, "body", "Body must be text of at most 4000 characters."),
        (Change::Edit { id: text("x"), name: text(""), body: text("") }, "id", "Invalid signature ID."),
        (Change::Edit { id: text(&A.replace('1', "9")), name: text("x"), body: text("") }, "id", "Signature does not exist."),
        (Change::Delete { id: A.to_uppercase() }, "id", "Invalid signature ID."),
        (Change::Reorder { ids: vec![id(A), id(A)] }, "orderedIds", "Order must contain unique signature IDs."),
        (Change::Reorder { ids: vec![id(A)] }, "orderedIds", "Order must contain every current signature ID exactly once."),
        (Change::Choose { id: Some(text(&A.replace('1', "9"))) }, "id", "Default signature must exist in the catalogue."),
    ];
    for (asked, field, message) in refusals {
        assert_eq!(wrong(change(&mut db, &asked)), (field, message.to_owned()), "{asked:?}");
    }
    assert_eq!(stored(&db), Some(two()));
}

/// A document the application would not have written is never taken for an
/// empty one, repaired or replaced.
#[test]
fn an_invalid_document_fails_the_change_and_stays() {
    let mut db = Db::new();
    let bad = [
        "", "{", "[]", r#"{"version":2,"entries":[],"defaultId":null}"#, r#"{"version":1,"entries":[]}"#,
        r#"{"version":1,"entries":[],"defaultId":null,"more":1}"#, r#"{"version":1,"entries":{},"defaultId":null}"#,
        &format!(r#"{{"version":1,"entries":[],"defaultId":"{A}"}}"#),
        &two().replace("\"One\"", "\" One\""), &two().replace(B, A), &two().replace("\"Two\"", "\"\""), &two().replace("\"name\":\"Two\",", ""),
    ];
    for document in bad {
        store(&db, document);
        let failed = db.store.write(|w| w.change_signatures(&Change::Choose { id: None }, 1 << 20));
        assert!(matches!(failed, Err(PersistenceError::Conflict(_))), "{document}");
        assert_eq!(stored(&db).as_deref(), Some(document));
    }
}

#[test]
fn a_document_larger_than_measured_is_left_to_be_measured_again() {
    let mut db = Db::new();
    store(&db, &two());
    let bytes = db.write(|w| w.signatures_bytes());
    assert_eq!(bytes, two().len() as u64);
    assert!(matches!(db.write(|w| w.change_signatures(&Change::Choose { id: None }, bytes - 1)), Attempt::Outgrown));
    assert_eq!(stored(&db), Some(two()));
    assert!(matches!(db.write(|w| w.change_signatures(&Change::Choose { id: None }, bytes)), Attempt::Decided(Ok(None))));
}

/// The most entries a document can have for its length, and the longest texts.
#[test]
fn a_change_of_any_document_fits_what_is_reserved_for_it() {
    let mut db = Db::new();
    let entry = |at: usize, body: &str| format!(r#"{{"id":"{at:08x}-0000-4000-8000-000000000001","name":"n","body":"{body}"}}"#);
    for (count, body) in [(4000, String::new()), (60, "漢".repeat(4000)), (60, "\\u0001".repeat(4000))] {
        let entries: Vec<String> = (0..count).map(|at| entry(at, &body)).collect();
        store(&db, &format!(r#"{{"version":1,"entries":[{}],"defaultId":null}}"#, entries.join(",")));
        let measured = db.write(|w| w.signatures_bytes());
        let request = Change::Edit { id: "00000007-0000-4000-8000-000000000001".to_owned(), name: "m".to_owned(), body: "漢".repeat(4000) };
        let (decided, peak) = crate::allocations::measure_charged(|| db.write(|w| w.change_signatures(&request, measured)));
        assert!(matches!(decided, Attempt::Decided(Ok(None))));
        let reserved = working_bytes(measured) + 3 * 12_000;
        assert!(peak <= reserved, "{count} entries: {peak} of {reserved} bytes");
    }
}
