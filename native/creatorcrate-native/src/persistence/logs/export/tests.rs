use std::sync::atomic::AtomicBool;

use rusqlite::params;
use serde_json::{Value, json};

use super::super::tests::{NOW, browse, corpus, fill};
use super::*;
use crate::allocations::measure_charged;
use crate::persistence::creation::tests::Db;

/// The export's text, put together as its client does, or why there is none.
fn exported(told: &[Value]) -> Result<String, (String, Option<String>)> {
    if told[0][0] == tag::REFUSED {
        assert_eq!(told.len(), 1, "a refusal tells nothing of the export");
        return Err((told[0][1].as_str().unwrap().to_owned(), told[0][2].as_str().map(str::to_owned)));
    }
    assert_eq!(told[0][0], tag::EXPORT, "the head comes first");
    let mut bytes = Vec::new();
    for (at, chunk) in told[1..].iter().enumerate() {
        assert_eq!(chunk[0], tag::CHUNK);
        let raw = base64::engine::general_purpose::STANDARD.decode(chunk[1].as_str().unwrap()).unwrap();
        assert!(raw.len() == CHUNK_BYTES || at + 2 == told.len(), "every chunk but the last is whole");
        bytes.extend(raw);
    }
    assert_eq!(told[0][1], bytes.len(), "its declared length");
    Ok(String::from_utf8(bytes).unwrap())
}

fn export(db: &Db, asked: &Asked) -> Result<String, (String, Option<String>)> {
    exported(&browse(db, |store, out| store.browse_log_export(out, asked, NOW)))
}

fn insert(db: &Db, row: &Value) {
    let text = |name: &str| row[name].as_str();
    db.conn()
        .execute(
            "INSERT INTO application_logs (id, occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                row["id"].as_i64(),
                row["occurred_at_ms"].as_i64(),
                text("level"),
                text("kind"),
                text("subsystem"),
                text("event"),
                text("message"),
                row["project_id"].as_i64(),
                text("correlation_id"),
                text("context_json")
            ],
        )
        .unwrap();
}

/// Whole files, byte for byte what the application's JavaScript wrote.
#[test]
fn an_export_is_the_file_the_application_made() {
    let mut files = 0;
    let db = Db::new();
    // The schema admits less than the application's exports were tested with.
    db.conn().execute_batch("PRAGMA writable_schema = ON; UPDATE sqlite_schema SET sql = 'CREATE TABLE application_logs (id INTEGER PRIMARY KEY, occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json)' WHERE name = 'application_logs';").unwrap();
    let mut wrong = Vec::new();
    for case in corpus("{\"rows\"") {
        let case: Value = serde_json::from_str(&case).unwrap();
        let rows = &case["rows"];
        files += 1;
        db.conn().execute("DELETE FROM application_logs", []).unwrap();
        rows.as_array().unwrap().iter().for_each(|row| insert(&db, row));
        let text = export(&db, &Asked::default()).unwrap();
        if text != case["text"] {
            let differs = text.lines().zip(case["text"].as_str().unwrap().lines()).find(|(a, b)| a != b);
            wrong.push(format!("{differs:?}\n  of {}", rows[0]["context_json"].to_string().chars().take(600).collect::<String>()));
        }
    }
    assert!(files > 20, "{files}");
    assert!(wrong.is_empty(), "{} of {files}:\n{}", wrong.len(), wrong[..wrong.len().min(5)].join("\n"));
}

#[test]
fn an_export_names_its_filters_and_refuses_what_is_none() {
    let db = Db::new();
    let hour = 3_600_000;
    for (id, age, level, kind, subsystem) in [
        (1, 2 * hour, "error", "diagnostic", "http"),
        (2, hour, "error", "diagnostic", "http"),
        (3, 1, "error", "diagnostic", "http"),
        (4, 1, "warn", "diagnostic", "http"),
        (5, 1, "error", "activity", "http"),
        (6, 1, "error", "diagnostic", "jobs"),
    ] {
        insert(&db, &json!({ "id": id, "occurred_at_ms": NOW - age, "level": level, "kind": kind, "subsystem": subsystem, "event": format!("event.{id}"), "message": "m", "context_json": "{}" }));
    }
    let asked = |level: &str, kind: &str, subsystem: &str, time: &str| {
        let text = |text: &str| (text != "-").then(|| text.to_owned());
        Asked { level: text(level), kind: text(kind), subsystem: text(subsystem), time: text(time), ..Asked::default() }
    };
    let events = |text: &str| text.lines().filter_map(|line| line.strip_prefix("Event: event.")).map(str::to_owned).collect::<Vec<_>>().join("");

    let all = export(&db, &asked("error", "diagnostic", "http", "hour")).unwrap();
    assert!(all.starts_with(concat!(
        "CreatorCrate Logs Export\n========================\n\nGenerated (UTC): 2026-10-08T12:00:00.000Z\nFilters:\n",
        "  Level: error\n  Kind: diagnostic\n  Subsystem: http\n  Time range: Last hour (entries at or after 2026-10-08T11:00:00.000Z)\n",
        "Entries exported: 2\nTimestamp range (UTC): 2026-10-08T11:00:00.000Z to 2026-10-08T11:59:59.999Z\nOrder: newest first\n\nPRIVACY NOTICE\n",
    )), "{all}");
    assert_eq!(events(&all), "32", "the one exactly an hour old is among them");
    assert!(all.contains("Review this file before sharing it.\n") && all.ends_with("\nEnd of export.\n"));

    let conn = db.conn();
    conn.execute("INSERT INTO app_meta (key, value) VALUES ('page_defaults.logs.level', 'warn'), ('page_defaults.logs.subsystem', 'gone')", []).unwrap();
    assert_eq!(events(&export(&db, &Asked::default()).unwrap()), "4", "not given: the saved default, while it is possible");
    assert_eq!(events(&export(&db, &asked("", "-", "-", "-")).unwrap()), "654321");
    let none = export(&db, &asked("fatal", "", "", "7d")).unwrap();
    assert!(none.contains("Entries exported: 0\nTimestamp range (UTC): no entries\n") && none.ends_with("\nNo log entries matched the selected filters.\n"));

    // Never taken for another: a wrong filter would export more.
    for (wrong, name) in [
        (asked("loud", "-", "-", "-"), "level"),
        (asked("-", "other", "-", "-"), "kind"),
        (asked("-", "-", "gone", "-"), "subsystem"),
        (asked("-", "-", "-", "year"), "time"),
    ] {
        assert_eq!(export(&db, &wrong), Err((UNSUPPORTED.to_owned(), Some(name.to_owned()))));
    }
}

#[test]
fn an_export_has_at_most_fifty_thousand_records() {
    let db = Db::new();
    fill(&db, RECORDS, NOW, 1);
    let text = export(&db, &Asked::default()).unwrap();
    assert!(text.contains("Entries exported: 50000\n") && text.contains("\n#50000  "));
    fill(&db, 1, NOW, 0);
    assert_eq!(export(&db, &Asked::default()), Err((TOO_MANY.to_owned(), None)));
    // It counts what matches, not what there is.
    let other = Asked { level: Some("fatal".to_owned()), ..Asked::default() };
    assert!(export(&db, &other).unwrap().contains("Entries exported: 0\n"));
}

/// Texts padded with spaces, of which a file keeps one: stored, they are
/// larger than any result may be, and their export is not.
#[test]
fn records_larger_than_a_result_are_still_exported() {
    let db = Db::new();
    db.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < 9000)
             INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json)
             SELECT i, 'info', 'activity', 's', 'e', 'a' || replace(hex(zeroblob(2046)), '0', ' ') || 'b', '{}' FROM n",
            [],
        )
        .unwrap();
    let stored = db.number("SELECT SUM(length(message)) FROM application_logs") as usize;
    assert!(stored > CEILING_BYTES, "{stored}");
    let text = export(&db, &Asked::default()).unwrap();
    assert!(text.len() < 3_000_000 && text.matches("\nMessage: a b\n").count() == 9_000);
}

/// Exactly 20 MiB, and one byte more. The result of the longest file, and
/// what is held beside it, are what was derived for them.
#[test]
fn an_export_has_at_most_twenty_mebibytes() {
    let db = Db::new();
    let insert = "INSERT INTO application_logs (id, occurred_at_ms, level, kind, subsystem, event, message, context_json) VALUES (?1, 1, 'info', 'activity', 's', 'e', ?2, ?3)";
    let value = "w ".repeat(999) + "ww";
    let context = Value::Object((0..8).map(|at| (format!("k{at}"), value.clone().into())).collect()).to_string();
    let conn = db.conn();
    let mut rows = conn.prepare(insert).unwrap();
    // As many as fit with room for the last, which is of any length.
    let measured = |db: &Db| browse(db, |store, out| store.browse_log_export(out, &Asked::default(), NOW))[0][1].as_u64();
    rows.execute(params![1_000, value, context]).unwrap();
    let one = measured(&db).unwrap() as usize;
    rows.execute(params![1_001, value, context]).unwrap();
    let each = measured(&db).unwrap() as usize - one;
    let more = (BYTES - one) / each - 2;
    for id in 2..=more {
        rows.execute(params![1_000 + id as i64, value, context]).unwrap();
    }
    // Records of nothing but a message fill it to exactly the most. Each takes
    // as much as the first beside its message.
    let short = BYTES - measured(&db).unwrap() as usize;
    rows.execute(params![5_000, "m", "{}"]).unwrap();
    let mut left = BYTES - measured(&db).unwrap() as usize;
    let bare = short - left - 1;
    let mut id = 5_001;
    while left > 0 {
        let message = if left <= bare + 2_000 { left - bare } else { (left - bare - 1).min(1_600) };
        rows.execute(params![id, "m".repeat(message), "{}"]).unwrap();
        left -= bare + message;
        id += 1;
    }
    let live = AtomicBool::new(false);
    let mut out = Snapshot::reserve(&live).unwrap();
    let (read, peak) = measure_charged(|| db.store.read(|store| store.browse_log_export(&mut out, &Asked::default(), NOW)));
    read.unwrap().unwrap();
    assert!(out.length() <= RESULT_BYTES && out.length() > RESULT_BYTES - 64, "{} of {RESULT_BYTES}", out.length());
    assert!(peak <= WORKING_BYTES, "{peak} of {WORKING_BYTES}");
    assert_eq!(measured(&db), Some(BYTES as u64));
    conn.execute("UPDATE application_logs SET subsystem = 'ss' WHERE id = 1000", []).unwrap();
    assert_eq!(export(&db, &Asked::default()), Err((TOO_LARGE.to_owned(), None)));
}

/// One snapshot, whatever is appended while it is read; and a read that is
/// stopping ends between two records with nothing told.
#[test]
fn an_export_is_one_snapshot_and_stops_with_its_service() {
    let db = Db::new();
    fill(&db, 3_000, NOW, 1);
    let told = browse(&db, |store, out| {
        // The transaction's snapshot begins with its first read.
        store.log_subsystems(&mut Redactor::new().unwrap())?;
        fill(&db, 500, NOW, 1);
        db.conn().execute("DELETE FROM application_logs WHERE event = 'e.7'", []).unwrap();
        store.browse_log_export(out, &Asked::default(), NOW)
    });
    let text = exported(&told).unwrap();
    assert!(text.contains("Entries exported: 3000\n") && text.contains("\nEvent: e.7\n") && text.contains("\n#3000  "));
    assert!(!text.contains("\n#3001  "));
    let stopping = AtomicBool::new(true);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    assert!(matches!(db.store.read(|store| store.browse_log_export(&mut out, &Asked::default(), NOW)).unwrap(), Err(Halt::Stopped)));
}

#[test]
fn a_context_is_accepted_as_the_applications_parser_accepts_it() {
    for (text, valid) in [
        ("{}", true), (" { \"a\" : [ 1 , -0.5e+3 , true , null , \"\\u00e9\\n\" ] } ", true), ("[]", true), ("\"\\ud83d\"", true), ("1e999", true),
        ("", false), ("{", false), ("{]", false), ("[1,]", false), ("{\"a\":1,}", false), ("{\"a\"}", false), ("{a:1}", false), ("01", false),
        ("1.", false), ("+1", false), ("\"\\x\"", false), ("\"\\u12g4\"", false), ("\"a\nb\"", false), ("\"a", false), ("tru", false), ("1 2", false),
        ("{\"a\":1 \"b\":2}", false), ("[1}", false), ("nul", false),
    ] {
        assert_eq!(accepted(text.as_bytes()), valid, "{text}");
        assert!(!valid || text.contains("\\ud83d") || text == "1e999" || serde_json::from_str::<Value>(text).is_ok(), "{text}");
    }
    // However deep: what is beyond the fourth level is not told.
    let deep = format!("{{\"a\":{}1{}}}", "[".repeat(8_000), "]".repeat(8_000));
    assert!(accepted(deep.as_bytes()) && !accepted(&deep.as_bytes()[..deep.len() - 2]));
    let db = Db::new();
    insert(&db, &json!({ "id": 1, "occurred_at_ms": i64::MAX, "level": "info", "kind": "activity", "subsystem": "s", "event": "e", "message": "m", "context_json": deep }));
    let text = export(&db, &Asked::default()).unwrap();
    assert!(text.contains("  a[0][0][0][0]: [truncated]\n") && text.contains("#1  Unknown time  INFO\n") && text.contains("no entries\n"), "{text}");
}
