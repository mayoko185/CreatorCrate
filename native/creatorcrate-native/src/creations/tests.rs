use super::*;
use crate::persistence::creation::TAG_CREATE;
use crate::persistence::creation::tests::{Db, OWNER};

fn asked(kind: &str, request: Value) -> Result<Read, Refused> {
    read(kind, request.as_object().unwrap(), OWNER.to_owned())
}

#[test]
fn a_request_names_a_type_the_core_completes_and_what_the_read_needs() {
    let tags = |more: Value| {
        let mut request = json!({ "operation_type": TAG_CREATE, "scope": "tags" });
        for (name, value) in more.as_object().unwrap() {
            request[name] = value.clone();
        }
        request
    };
    let id = "a".repeat(32);
    assert!(asked("creation_status", tags(json!({ "operation_id": id }))).is_ok());
    let category = json!({ "operation_type": "projects.asset-category.disabled.create", "scope": "project:1:asset-categories", "operation_id": id });
    assert!(asked("creation_status", category).is_ok());
    assert!(asked("creation_list", tags(json!({ "limit": 50, "after": { "rank": 2, "issued_at": 5, "operation_id": id } }))).is_ok());
    for (kind, request, code) in [
        ("creation_status", json!({ "operation_type": "projects.asset-category.create", "scope": "project:1:asset-categories", "operation_id": id }), "unsupported_type"),
        ("creation_status", json!({ "operation_type": "projects.asset-category.disabled.create", "scope": "project:01:asset-categories", "operation_id": id }), "invalid_scope"),
        ("creation_status", json!({ "operation_type": TAG_CREATE, "scope": "books", "operation_id": id }), "invalid_scope"),
        ("creation_status", tags(json!({ "operation_id": "A" })), "input_invalid"),
        ("creation_list", tags(json!({})), "malformed_message"),
        ("creation_list", tags(json!({ "limit": 51 })), "malformed_message"),
        ("creation_list", tags(json!({ "limit": 5, "after": { "rank": 3, "issued_at": 5, "operation_id": id } })), "malformed_message"),
    ] {
        assert_eq!(asked(kind, request.clone()).err().map(|(code, _)| code), Some(code), "{kind} {request}");
    }
}

/// However long the names are, a page stays within a read's result; what did
/// not fit is told by the next one.
#[test]
fn a_page_of_the_longest_results_is_cut_and_continued() {
    let db = Db::new();
    let conn = db.conn();
    for index in 0..50 {
        // The widest a name is once encoded: 100 control characters.
        let name = format!("{}{index:02}", "\u{1}".repeat(98));
        conn.execute("INSERT INTO tags (id, display_name, normalized_name) VALUES (?1, ?2, ?2)", rusqlite::params![1000 + index, name]).unwrap();
        let id = format!("{index:032x}");
        conn.execute(
            "INSERT INTO creation_operations
                 (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'tags', 'issued', 1, 9, 1)",
            rusqlite::params![id, crate::persistence::tests::GENERATION, OWNER, TAG_CREATE],
        )
        .unwrap();
        conn.execute(
            "UPDATE creation_operations SET state = 'accepted', fingerprint_version = 1, payload_fingerprint = ?2, accepted_at = 2, updated_at = 2
             WHERE operation_id = ?1",
            rusqlite::params![id, "a".repeat(64)],
        )
        .unwrap();
        conn.execute(
            "UPDATE creation_operations SET state = 'committed', resolved_at = 3, updated_at = 3, result_version = 1, result_refs = ?2
             WHERE operation_id = ?1",
            rusqlite::params![id, format!(r#"[{{"kind":"tag","id":{},"key":"{id}"}}]"#, 1000 + index)],
        )
        .unwrap();
        conn.execute("INSERT INTO tag_creation_operations (tag_id, operation_id) VALUES (?1, ?2)", rusqlite::params![1000 + index, id]).unwrap();
    }
    let (mut told, mut pages, mut after) = (0, 0, Value::Null);
    loop {
        let page = asked("creation_list", json!({ "operation_type": TAG_CREATE, "scope": "tags", "limit": 50, "after": after })).unwrap()(&db.store).unwrap();
        assert!(page.to_string().len() as u64 <= crate::jobs::resources::READ_RESULT_BYTES);
        let operations = page["operations"].as_array().unwrap();
        told += operations.len();
        pages += 1;
        let last = operations.last().unwrap();
        after = json!({ "rank": last["rank"], "issued_at": last["issued_at"], "operation_id": last["operation_id"] });
        if page["more"] == false {
            break;
        }
    }
    assert_eq!((told, pages > 1), (50, true));
}
