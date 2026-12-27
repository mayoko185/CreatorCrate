//! The application's log against a real database with the application's own
//! schema, and its redaction against what the application's own JavaScript
//! made of the same texts and records (`corpus.jsonl`: `[text, stored, shown,
//! exported]`, `{ record, stored }` and `{ rows, text }`).

use serde_json::{Value, json};

use super::*;
use crate::allocations::measure_charged;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;

/// 2026-10-08T12:00:00Z, when the corpus was made.
pub(super) const NOW: i64 = 1_791_460_800_000;

/// The lines of the corpus that begin with `beginning`.
pub(super) fn corpus(beginning: &str) -> Vec<String> {
    // Many more of them, made the same way, where the caller has them.
    let more = std::env::var_os("CREATORCRATE_LOG_CORPUS").map(|path| std::fs::read_to_string(path).unwrap());
    let own = include_str!("corpus.jsonl");
    own.lines().chain(more.iter().flat_map(|more| more.lines())).filter(|line| line.starts_with(beginning)).map(str::to_owned).collect()
}

pub(super) fn browse(db: &Db, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    records(|out| db.store.read(|store| read(store, out)).unwrap())
}

/// Adds `count` records, `step` apart up to `newest`, all as `like`.
pub(crate) fn fill(db: &Db, count: i64, newest: i64, step: i64) {
    db.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?1)
             INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json)
             SELECT ?2 - i * ?3, 'info', 'activity', 'many', 'e.' || i, 'm', '{}' FROM n",
            params![count, newest, step],
        )
        .unwrap();
}

fn append(more: Value) -> Result<Record, &'static str> {
    let mut request = json!({
        "occurred_at_ms": NOW, "level": "info", "kind": "activity", "subsystem": "s", "event": "e", "message": "m", "context": {},
    });
    for (name, value) in more.as_object().unwrap() {
        request[name] = value.clone();
    }
    Record::parse(Node::root(request.to_string().as_bytes()), &mut Redactor::new().unwrap())
}

/// An exact copy of the application's decisions, on every text of the corpus.
#[test]
fn a_text_is_stored_shown_and_exported_as_the_application_does() {
    let mut redactor = Redactor::exporting().unwrap();
    let (mut out, mut texts) = (String::new(), 0);
    let mut wrong = Vec::new();
    for case in corpus("[") {
        let [text, stored, shown, exported]: [String; 4] = serde_json::from_str(&case).unwrap();
        let text = text.as_str();
        texts += 1;
        if !redactor.stored(text, safe::SHOWN_UNITS, &mut out) {
            out.clear();
        }
        let mut told = vec![out.clone()];
        redactor.shown(text, &mut out);
        told.push(out.clone());
        if out.is_empty() {
            out.push('\u{2014}');
        }
        redactor.exported(&mut out);
        told.push(out.clone());
        if told != [stored.as_str(), shown.as_str(), exported.as_str()] {
            wrong.push(json!([text, stored, shown, exported, told]).to_string());
        }
    }
    assert!(texts > 300, "{texts}");
    assert!(wrong.is_empty(), "{} of {texts}:\n{}", wrong.len(), wrong[..wrong.len().min(6)].join("\n"));
}

/// Of every record the application's logger was given, sent here both as it
/// was given and, for one without an error of its own, as the logger projects
/// it: that is checked and redacted a second time.
#[test]
fn a_record_is_stored_as_the_application_stores_it() {
    let mut records = 0;
    for case in corpus("{\"record\"") {
        records += 1;
        let [record, stored, again] = Node::root(case.as_bytes()).fields(["record", "stored", "again"]);
        let (record, stored) = (record.unwrap(), stored.unwrap());
        // As the texts have them: a parsed tree has its members in another
        // order, and the order decides which of them are kept.
        let request = |from: Node<'_>, context: &str, error: &str| {
            let names = ["level", "kind", "subsystem", "event", "message", "projectId", "correlationId"];
            let raw = from.fields(names).map(|node| std::str::from_utf8(node.unwrap().raw()).unwrap());
            let request = format!(
                r#"{{"occurred_at_ms":{NOW},"level":{},"kind":{},"subsystem":{},"event":{},"message":{},"project_id":{},"correlation_id":{},"context":{context},"error":{error}}}"#,
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6]
            );
            Record::parse(Node::root(request.as_bytes()), &mut Redactor::new().unwrap())
        };
        let [context, error] = record.fields(["context", "error"]).map(|node| node.map_or("null", |node| std::str::from_utf8(node.raw()).unwrap()));
        let given = request(record, context, error);
        if stored.raw() == b"null" {
            assert!(given.is_err(), "{case}");
            continue;
        }
        let projected = again.map(|again| {
            let kept = stored.fields(["context"])[0].unwrap().string().unwrap();
            (request(stored, &kept, "null"), again)
        });
        for (told, stored) in [Some((given, stored)), projected].into_iter().flatten() {
            let told = told.unwrap_or_else(|why| panic!("{why}: {case}"));
            let stored: Value = serde_json::from_slice(stored.raw()).unwrap();
            let text = |name: &str| stored[name].as_str().map(str::to_owned);
            assert_eq!(
                (Some(told.level.to_owned()), Some(told.kind.to_owned()), Some(told.subsystem), Some(told.event), Some(told.message)),
                (text("level"), text("kind"), text("subsystem"), text("event"), text("message")),
                "{case}"
            );
            assert_eq!((told.project, told.correlation), (stored["projectId"].as_i64(), text("correlationId")), "{case}");
            let context: Value = serde_json::from_str(stored["context"].as_str().unwrap()).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&told.context).unwrap(), context, "{case}");
        }
    }
    assert!(records > 20, "{records}");
}

#[test]
fn a_record_is_refused_beyond_what_the_schema_admits() {
    // Every text at its most bytes, and one more. Units and bytes differ.
    for (name, most) in [("subsystem", 64), ("event", 128), ("message", 4096), ("correlation_id", 128)] {
        assert!(append(json!({ name: "x".repeat(most) })).is_ok(), "{name}");
        let shortened = append(json!({ name: "x".repeat(most + 1) }));
        assert!(shortened.is_ok(), "{name} is shortened to its most units");
        assert!(append(json!({ name: "é".repeat(most / 2) })).is_ok(), "{name}");
        assert!(append(json!({ name: "é".repeat(most / 2 + 1) })).is_err(), "{name}");
    }
    for (name, wrong) in [
        ("level", json!("notice")), ("level", json!("DEBUG")), ("level", json!(1)), ("kind", json!("audit")), ("kind", Value::Null),
        ("occurred_at_ms", json!(-1)), ("occurred_at_ms", json!(1.5)), ("occurred_at_ms", json!("1")), ("occurred_at_ms", json!(1i64 << 53)),
        ("project_id", json!(0)), ("project_id", json!(-7)), ("project_id", json!("7")), ("project_id", json!(1i64 << 53)),
        ("subsystem", json!(" \n")), ("event", json!("")), ("message", Value::Null), ("message", json!(5)), ("correlation_id", json!(5)),
        ("context", json!([])), ("context", json!("x")), ("error", json!("x")),
    ] {
        assert!(append(json!({ name: wrong.clone() })).is_err(), "{name} {wrong}");
    }
    for level in LEVELS {
        assert_eq!(append(json!({ "level": level })).unwrap().level, level);
    }
    assert_eq!(append(json!({ "correlation_id": " " })).unwrap().correlation, None, "one that says nothing is none");
    // The longest context, and one byte more: 8 members of 2,000, then one.
    let mut context: serde_json::Map<String, Value> = (0..8).map(|at| (format!("k{at}"), "x".repeat(2_000).into())).collect();
    let rest = CONTEXT_BYTES - Value::Object(context.clone()).to_string().len() - r#","z":"""#.len();
    for (length, fits) in [(rest, true), (rest + 1, false)] {
        context.insert("z".to_owned(), "x".repeat(length).into());
        let made = append(json!({ "context": context }));
        assert_eq!(made.as_ref().map(|record| record.context.len()).ok(), fits.then_some(CONTEXT_BYTES));
    }
}

#[test]
fn a_context_keeps_its_bounds_and_an_error_only_what_tells_it() {
    let context = |given: Value| serde_json::from_str::<Value>(&append(json!({ "context": given })).unwrap().context).unwrap();
    assert_eq!(
        context(json!({ "a": { "b": { "c": { "d": { "e": "deep" }, "f": 1 } } }, "g": [[[[["x"]]]]] })),
        json!({ "a": { "b": { "c": { "d": { "e": TRUNCATED }, "f": 1 } } }, "g": [[[[TRUNCATED]]]] })
    );
    // One count for every entry, however they are nested.
    let wide: Vec<Value> = (0..20).map(|_| json!([1, 2, 3, 4, 5, 6, 7, 8, 9])).collect();
    let told = context(json!({ "a": "x", "wide": wide, "z": "y" }));
    assert_eq!((told["z"].clone(), told["truncated"].clone()), (Value::Null, json!(TRUNCATED)));
    assert!(told.to_string().matches(|c: char| c.is_ascii_digit()).count() < CONTEXT_ENTRIES);
    assert_eq!(
        context(json!({ "watermarkId": 17, "watermark": 1, "watermarkPath": "x", "sessionToken": "t", "note": "password = p", "at": "/srv/x" })),
        json!({ "watermarkId": 17, "watermark": REDACTED, "watermarkPath": REDACTED, "sessionToken": REDACTED, "note": safe::SECRET, "at": safe::PATH })
    );
    for id in [json!(0), json!(-1), json!(1.5), json!("17"), json!([17]), json!({ "id": 17 }), json!(9_007_199_254_740_992i64)] {
        assert_eq!(context(json!({ "watermarkId": id })), json!({ "watermarkId": REDACTED }));
    }
    let failed = append(json!({
        "context": { "error": "x", "n": 1 },
        "error": { "name": "TypeError", "message": "Failed at C:\\x\\y.txt", "code": "EFAIL", "stack": "at x", "path": "/etc", "cause": {} },
    }));
    assert_eq!(
        serde_json::from_str::<Value>(&failed.unwrap().context).unwrap(),
        json!({ "n": 1, "error": { "name": "TypeError", "message": safe::PATH, "code": "EFAIL" } })
    );
}

/// What decoding holds is what was reserved for it, for the largest request.
#[test]
fn a_record_is_made_within_what_is_reserved_for_it() {
    let members: serde_json::Map<String, Value> = (0..4).map(|at| (format!("k{at}"), "\"\\é漢 ".repeat(330).into())).collect();
    let mut request = json!({
        "occurred_at_ms": NOW, "level": "error", "kind": "diagnostic", "subsystem": "s".repeat(64), "event": "e".repeat(128),
        "message": "\"m\\".repeat(1365), "correlation_id": "c".repeat(128), "context": members,
    })
    .to_string();
    request.insert_str(1, &format!("\"spare\":\"{}\",", "\\u0041".repeat((REQUEST_BYTES - request.len() - 12) / 6)));
    assert!(request.len() <= REQUEST_BYTES && request.len() > REQUEST_BYTES - 64);
    let ((made, held), peak) = measure_charged(|| {
        let mut redactor = Redactor::new().unwrap();
        let made = Record::parse(Node::root(request.as_bytes()), &mut redactor).unwrap();
        let held = made.context.len();
        (made, held)
    });
    assert!(held > 10_000 && peak <= PARSING_BYTES, "{peak} of {PARSING_BYTES}");
    let texts = [&made.subsystem, &made.event, &made.message, made.correlation.as_ref().unwrap(), &made.context];
    assert!(texts.iter().all(|text| text.capacity() == text.len()), "no text keeps more than it needs");
}

#[test]
fn a_record_is_appended_for_a_project_that_is_gone_too() {
    let mut db = Db::new();
    let record = append(json!({ "project_id": 4_000, "correlation_id": "job-1", "context": { "n": 1 } })).unwrap();
    db.write(|w| w.append_log(&record));
    assert_eq!(
        db.text("SELECT json_array(occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json) FROM application_logs"),
        Some(json!([NOW, "info", "activity", "s", "e", "m", 4_000, "job-1", "{\"n\":1}"]).to_string())
    );
    // Whatever it names, it is a record and nothing else.
    let clearing = append(json!({ "event": "logging.cleared", "context": { "deletedCount": 1 } })).unwrap();
    db.write(|w| w.append_log(&clearing));
    assert_eq!(db.number("SELECT COUNT(*) FROM application_logs"), 2);
}

#[test]
fn a_record_is_kept_for_exactly_ninety_days() {
    let mut db = Db::new();
    for (age, event) in [(RETENTION_MS - 1, "younger"), (RETENTION_MS, "exactly"), (RETENTION_MS + 1, "older")] {
        fill(&db, 1, NOW - age, 0);
        db.conn().execute("UPDATE application_logs SET event = ?1 WHERE event = 'e.0'", [event]).unwrap();
    }
    assert_eq!(RETENTION_MS, 90 * 24 * 60 * 60 * 1000);
    assert_eq!(db.write(|w| w.prune_logs(NOW)), (1, false));
    assert_eq!(db.text("SELECT group_concat(event) FROM (SELECT event FROM application_logs ORDER BY id)").as_deref(), Some("younger,exactly"));
    assert_eq!(db.write(|w| w.prune_logs(NOW)), (0, false));
}

/// The oldest go first, of one instant the lowest id, in transactions of a
/// bounded number each; what SQLite and this hold does not grow with a table
/// that is far too large.
#[test]
fn no_more_than_fifty_thousand_records_are_kept() {
    let mut db = Db::new();
    // 11 records share the instant at which the limit falls.
    fill(&db, RECORDS - 5, NOW, 1);
    let edge = NOW - RECORDS;
    fill(&db, 11, edge, 0);
    fill(&db, 4_200, edge - 1, 1);
    fill(&db, 1_500, NOW - RETENTION_MS - 1, 1);
    let shared = format!("SELECT group_concat(id) FROM (SELECT id FROM application_logs WHERE occurred_at_ms = {edge} ORDER BY id)");
    let eleven = db.text(&shared).unwrap();
    let mut steps = Vec::new();
    loop {
        let (removed, more) = db.write(|w| {
            let (step, peak) = measure_charged(|| w.prune_logs(NOW));
            assert!(peak < 64 * 1024, "{peak}");
            step
        });
        steps.push(removed);
        if !more {
            break;
        }
    }
    assert_eq!(steps, [PRUNED, PRUNED, 1_706], "{} beyond the limit and 1,500 too old", 4_200 + 6);
    assert_eq!(db.number("SELECT COUNT(*) FROM application_logs"), RECORDS);
    // Of the 11, the 6 of the lowest ids are gone.
    assert_eq!(db.text(&shared).unwrap(), eleven.split(',').skip(6).collect::<Vec<_>>().join(","));
    assert_eq!(db.number(&format!("SELECT COUNT(*) FROM application_logs WHERE occurred_at_ms < {edge}")), 0);
    assert_eq!(db.write(|w| w.prune_logs(NOW)), (0, false));
}

#[test]
fn clearing_leaves_exactly_the_record_that_says_so_or_changes_nothing() {
    let mut db = Db::new();
    fill(&db, 120, NOW, 1);
    let failed: Result<(), _> = db.store.write(|w| {
        w.clear_logs(NOW)?.unwrap();
        Err(PersistenceError::Conflict("after it".to_owned()))
    });
    assert!(failed.is_err());
    assert_eq!(db.number("SELECT COUNT(*) FROM application_logs"), 120, "both or neither");
    assert_eq!(db.write(|w| w.clear_logs(NOW)), Ok(120));
    let kept = "SELECT json_group_array(json_array(occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json)) FROM application_logs";
    let marker = json!([[NOW, "info", "activity", "settings", "logging.cleared", "Application logs cleared.", null, null, "{\"deletedCount\":120}"]]);
    assert_eq!(db.text(kept), Some(marker.to_string()));
    assert_eq!(db.write(|w| w.clear_logs(NOW + 1)), Ok(1), "the earlier marker is a record like any other");
    assert_eq!(db.number("SELECT COUNT(*) FROM application_logs"), 1);
}

fn asked(more: Value) -> Asked {
    let text = |name: &str| more[name].as_str().map(str::to_owned);
    Asked {
        level: text("level"),
        kind: text("kind"),
        subsystem: text("subsystem"),
        time: text("time"),
        page_size: text("page_size"),
        page: more["page"].as_i64().unwrap_or(1),
    }
}

fn save(db: &Db, options: &[(&str, &str)]) {
    for (name, value) in options {
        db.conn().execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('page_defaults.logs.' || ?1, ?2)", [name, value]).unwrap();
    }
}

#[test]
fn a_page_is_one_projection_of_the_filters_in_effect() {
    let db = Db::new();
    for (at, level, kind, subsystem) in [(1, "warn", "activity", "http"), (2, "error", "diagnostic", "http"), (3, "error", "activity", "token=x"), (4, "error", "diagnostic", "jobs")] {
        db.conn()
            .execute(
                "INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, project_id, context_json) VALUES (?1, ?2, ?3, ?4, 'e' || ?1, 'm', 70, '{not json')",
                params![at, level, kind, subsystem],
            )
            .unwrap();
    }
    let page = |more: Value| {
        let told = browse(&db, |store, out| store.browse_logs(out, &asked(more), NOW));
        let events: Vec<i64> = told.iter().filter(|record| record[0] == tag::RECORD).map(|record| record[2].as_i64().unwrap()).collect();
        (told[0].clone(), events, told)
    };
    let (head, events, told) = page(json!({}));
    assert_eq!(head, json!([tag::PAGE, 4, 1, 1, "", "", "", "", "50", "local", "enabled"]));
    assert_eq!(events, [4, 3, 2, 1], "newest first");
    assert_eq!(told.last().unwrap(), &json!([tag::RECORD, 1, 1, "warn", "activity", "http", "e1", "m", 70, null, "{not json"]), "as it is stored");
    let choices: Vec<Value> = told.iter().filter(|record| record[0] == tag::CHOICE).map(|record| json!([record[1], record[2]])).collect();
    let mut expected: Vec<Value> = LEVELS.iter().map(|level| json!(["level", level])).collect();
    expected.extend(KINDS.iter().map(|kind| json!(["kind", kind])));
    // A name that is not shown is no choice, and filters nothing.
    expected.extend([json!(["subsystem", "http"]), json!(["subsystem", "jobs"])]);
    assert_eq!(choices, expected);
    assert_eq!(page(json!({ "subsystem": "token=x" })).1, [4, 3, 2, 1]);
    let same = browse(&db, |store, out| store.browse_log_choices(out));
    assert_eq!(same.iter().map(|record| json!([record[1], record[2]])).collect::<Vec<_>>(), expected);

    // Not given: the saved default. Empty: none. Not known: the default.
    save(&db, &[("level", "error"), ("kind", "nonsense"), ("subsystem", "http"), ("page_size", "25"), ("timezone", "UTC")]);
    let (head, events, _) = page(json!({}));
    assert_eq!(head, json!([tag::PAGE, 1, 1, 1, "error", "", "http", "", "25", "UTC", "enabled"]));
    assert_eq!(events, [2]);
    assert_eq!(page(json!({ "level": "", "subsystem": "" })).1, [4, 3, 2, 1]);
    assert_eq!(page(json!({ "level": "loud", "subsystem": "gone", "page_size": "7" })).0, head);
    assert_eq!(page(json!({ "kind": "diagnostic", "subsystem": "" })).1, [4, 2]);
    save(&db, &[("subsystem", "gone"), ("time", "hour")]);
    assert_eq!(page(json!({})).0, json!([tag::PAGE, 0, 1, 1, "error", "", "", "hour", "25", "UTC", "enabled"]));
}

#[test]
fn a_page_beyond_the_last_is_the_last_and_a_range_begins_exactly() {
    let db = Db::new();
    fill(&db, 260, NOW, 60_000);
    let page = |more: Value| browse(&db, |store, out| store.browse_logs(out, &asked(more), NOW));
    let numbers = |told: &[Value]| (told[0][1].clone(), told[0][2].clone(), told[0][3].clone(), told.iter().filter(|record| record[0] == tag::RECORD).count());
    assert_eq!(numbers(&page(json!({ "page_size": "100", "page": 9 }))), (json!(260), json!(3), json!(3), 60));
    assert_eq!(numbers(&page(json!({ "page_size": "100", "page": i64::MAX }))), (json!(260), json!(3), json!(3), 60));
    // The record exactly an hour old is within the hour, and no older one.
    let hour = page(json!({ "time": "hour", "page_size": "100" }));
    assert_eq!(numbers(&hour), (json!(61), json!(1), json!(1), 61));
    assert_eq!(hour.last().unwrap()[2], json!(NOW - 3_600_000));
    // No more than 100 subsystems, in their order.
    for at in (0..150).rev() {
        db.conn().execute("INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json) VALUES (1, 'info', 'activity', ?1, 'e', 'm', '{}')", [format!("a{at:03}")]).unwrap();
    }
    let told = page(json!({}));
    let names: Vec<&str> = told.iter().filter(|record| record[1] == "subsystem").map(|record| record[2].as_str().unwrap()).collect();
    assert_eq!((names.len(), names[0], names[99]), (100, "a000", "a099"));
}

/// 100 records at the schema's bounds, of characters whose JSON is longest.
#[test]
fn the_largest_page_is_a_small_part_of_a_result() {
    let db = Db::new();
    let texts: Vec<String> = [(16, "\u{1}"), (64, "\u{1}"), (64, "\u{1}"), (128, "\u{1}"), (4_096, "\u{1}"), (128, "\u{1}"), (16_384, "\u{1}")]
        .iter()
        .map(|(bytes, unit)| unit.repeat(*bytes))
        .collect();
    for _ in 0..100 {
        db.conn()
            .execute(
                "INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, correlation_id, context_json, project_id) VALUES (9007199254740991, ?1, ?2, ?3, ?4, ?5, ?6, ?7, 9007199254740991)",
                rusqlite::params_from_iter(&texts),
            )
            .unwrap();
    }
    let live = std::sync::atomic::AtomicBool::new(false);
    let mut out = Snapshot::reserve(&live).unwrap();
    // With as many choices as there can be, of the longest names.
    for at in 0..120 {
        let name = format!("{at:03}{}", "s".repeat(61));
        db.conn().execute("INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json) VALUES (1, 'info', 'activity', ?1, 'e', 'm', '{}')", [name]).unwrap();
    }
    let largest = Asked { page_size: Some("100".to_owned()), page: 1, ..Asked::default() };
    let (read, peak) = measure_charged(|| db.store.read(|store| store.browse_logs(&mut out, &largest, NOW)));
    read.unwrap().unwrap();
    assert!(peak <= PAGE_BYTES && PAGE_BYTES <= 131_072, "{peak} of {PAGE_BYTES}");
    assert!((12_500_000..=12_576_924).contains(&out.length()), "{}", out.length());
}
