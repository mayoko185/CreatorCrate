//! The preset decisions, their keyed creations and the system presets, against
//! a real database with the application's own schema.

use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use super::*;
use crate::persistence::category::ledger::{Capability, Fingerprint};
use crate::persistence::creation::tests::{Db, OWNER};
use crate::persistence::creation::{Admission, Completion, Entity, Kind, Resolved, Settled};
use crate::persistence::tests::GENERATION;

const DAY_MS: i64 = 86_400_000;
const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PNG: &str = r#"{"format":"png","originalHandling":"keep"}"#;

/// Every record of one read, decoded.
pub(crate) fn records(read: impl FnOnce(&mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let stopping = AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    read(&mut out).unwrap();
    std::str::from_utf8(out.bytes()).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn count(db: &Db, table: &str) -> i64 {
    db.number(&format!("SELECT COUNT(*) FROM {table}"))
}

fn add(db: &mut Db, kind: Type, name: &str, config: &str) -> PresetRow {
    db.write(|w| w.add_preset(kind, name, config)).unwrap()
}

/// Both transactions of one delivery.
fn deliver(db: &mut Db, claims: &Claims, body: &dyn Fn(&Write<'_>) -> Result<Decided<(Entity, i64)>, PersistenceError>) -> Completion {
    let fingerprint = Fingerprint::new(1, FP).unwrap();
    if let Admission::Settled(settled) = db.write(|w| w.admit_keyed_creation(claims, &fingerprint)) {
        return Completion::Settled(settled);
    }
    db.write(|w| w.complete_keyed_creation(claims, &fingerprint, body))
}

fn issued(db: &Db, digit: char, kind: Kind) -> Claims {
    let id: String = std::iter::repeat_n(digit, 32).collect();
    db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    Claims::new(kind, &id, GENERATION, OWNER, crate::persistence::now_ms() + DAY_MS, Capability::Deliver).unwrap()
}

fn replayed(completion: Completion) -> Resolved {
    match completion {
        Completion::Settled(Settled::Terminal(receipt)) => receipt.result.expect("a committed receipt"),
        other => panic!("no receipt: {other:?}"),
    }
}

#[test]
fn a_preset_is_stored_normalized_under_a_name_unique_but_for_case_in_its_type() {
    let mut db = Db::new();
    let preset = add(&mut db, Type::Convert, " Web ", r#"{ "quality" : 9e1, "originalHandling":"move","format":"webp" }"#);
    assert_eq!((preset.display_name.as_str(), preset.kind), ("Web", Type::Convert));
    assert_eq!(
        db.text(&format!("SELECT config_json FROM processing_presets WHERE id = {}", preset.id)).unwrap(),
        r#"{"format":"webp","originalHandling":"move","quality":90}"#
    );
    let taken = db.write(|w| w.add_preset(Type::Convert, "WEB", PNG)).unwrap_err();
    assert_eq!((taken.code, taken.fields[0].field, taken.fields[0].message.as_str()), (NAME_TAKEN, "displayName", NAME_CONFLICT_MESSAGE));
    add(&mut db, Type::Watermark, "WEB", "{}");
    let invalid = |db: &mut Db, name: &str, config: &str| {
        let refusal = db.write(|w| w.add_preset(Type::Convert, name, config)).unwrap_err();
        (refusal.code, refusal.fields[0].field)
    };
    assert_eq!(invalid(&mut db, " ", PNG), (INVALID, "displayName"));
    assert_eq!(invalid(&mut db, "X", r#"{"format":"x"}"#), (INVALID, "config"));
    assert_eq!(invalid(&mut db, "X", "{"), (INVALID, "config"));
    assert_eq!(count(&db, "processing_presets"), 2);
}

#[test]
fn renaming_replacing_and_deleting_tell_what_they_changed() {
    let mut db = Db::new();
    let id = add(&mut db, Type::Convert, "One", PNG).id;
    add(&mut db, Type::Convert, "Two", PNG);
    db.conn().execute("UPDATE processing_presets SET updated_at = 'before'", []).unwrap();
    let updated = |db: &Db| db.text(&format!("SELECT updated_at FROM processing_presets WHERE id = {id}")).unwrap();

    assert!(!db.write(|w| w.rename_preset(id, " One ")).unwrap().1);
    assert!(!db.write(|w| w.replace_preset(id, r#"{"quality":85,"format":"png","originalHandling":"keep"}"#)).unwrap().1);
    assert_eq!(updated(&db), "before", "what means the same is not written");
    let (renamed, changed) = db.write(|w| w.rename_preset(id, "ONE")).unwrap();
    assert_eq!((renamed.display_name.as_str(), changed), ("ONE", true));
    assert!(db.write(|w| w.replace_preset(id, r#"{"quality":84,"format":"png","originalHandling":"keep"}"#)).unwrap().1);
    assert_ne!(updated(&db), "before");

    let code = |decided: Decided<(PresetRow, bool)>| decided.unwrap_err().code;
    assert_eq!(code(db.write(|w| w.rename_preset(id, "two"))), "PRESET_NAME_CONFLICT");
    assert_eq!(code(db.write(|w| w.rename_preset(id, ""))), "INVALID_PRESET_NAME");
    assert_eq!(code(db.write(|w| w.rename_preset(99, ""))), NOT_FOUND);
    assert_eq!(code(db.write(|w| w.replace_preset(99, PNG))), NOT_FOUND);
    assert_eq!(code(db.write(|w| w.replace_preset(id, "null"))), "INVALID_PRESET_CONFIG");
    assert_eq!(code(db.write(|w| w.replace_preset(id, r#"{"watermarkPath":1}"#))), "PRESET_FIELD_NOT_ALLOWED");

    // One whose stored settings are none is refused, and can be deleted.
    db.conn().execute("UPDATE processing_presets SET config_json = '{\"format\":1}' WHERE id = ?1", [id]).unwrap();
    assert_eq!(code(db.write(|w| w.rename_preset(id, "Three"))), STORED_INVALID);
    assert_eq!(code(db.write(|w| w.replace_preset(id, PNG))), STORED_INVALID);
    assert_eq!(db.write(|w| w.delete_preset(id)).unwrap().display_name, "ONE");
    assert_eq!(db.write(|w| w.delete_preset(id)).unwrap_err().code, NOT_FOUND);
}

#[test]
fn a_keyed_preset_replays_as_it_is_now_and_never_as_another() {
    let mut db = Db::new();
    let ticket = issued(&db, 'a', Kind::Preset(Type::Convert));
    let create = |ticket: &Claims, name: &'static str| {
        let ticket = ticket.clone();
        move |w: &Write<'_>| {
            Ok(match w.add_preset(Type::Convert, name, PNG)? {
                Ok(preset) => {
                    w.record_created_preset(preset.id, &ticket)?;
                    let id = preset.id;
                    Ok((Entity::Preset(preset), id))
                }
                Err(refusal) => Err(refusal),
            })
        }
    };
    let Completion::Committed(Entity::Preset(created)) = deliver(&mut db, &ticket, &create(&ticket, "Mine")) else { panic!("not committed") };
    assert_eq!(
        db.text("SELECT result_refs FROM creation_operations").unwrap(),
        format!(r#"[{{"kind":"processing_preset","id":{},"key":"{}"}}]"#, created.id, ticket.operation_id())
    );
    db.write(|w| w.rename_preset(created.id, "Renamed")).unwrap();
    db.write(|w| w.replace_preset(created.id, r#"{"format":"gif","originalHandling":"keep"}"#)).unwrap();
    let Resolved::Available(entity) = replayed(deliver(&mut db, &ticket, &create(&ticket, "Mine"))) else { panic!("not available") };
    assert_eq!(entity.json(), json!({ "id": created.id, "operation_type": "convert", "display_name": "Renamed" }));
    let read = |db: &Db| records(|out| db.store.browse_created_presets(out, &[ticket.operation_id().to_owned()]));
    let told = read(&db);
    assert_eq!(told[0], json!([tag::CREATED, ticket.operation_id(), null, null, null]));
    assert_eq!(told[1][3], json!("Renamed"));
    assert_eq!(told[1][8], json!(r#"{"format":"gif","originalHandling":"keep","quality":85}"#));

    // Another under the same id and name is not the operation's.
    db.write(|w| w.delete_preset(created.id)).unwrap();
    assert_eq!(add(&mut db, Type::Convert, "Renamed", PNG).id, created.id);
    assert_eq!(replayed(deliver(&mut db, &ticket, &create(&ticket, "Mine"))), Resolved::Deleted);
    assert_eq!(read(&db).len(), 1);

    // A refusal is a receipt with nothing written beside it.
    let refused = issued(&db, 'b', Kind::Preset(Type::Convert));
    let Completion::Rejected(refusal) = deliver(&mut db, &refused, &create(&refused, "RENAMED")) else { panic!("not rejected") };
    assert_eq!(refusal.code, NAME_TAKEN);
    assert_eq!((count(&db, "processing_presets"), count(&db, "processing_preset_creation_operations")), (1, 0));
    assert_eq!(db.text("SELECT outcome_code FROM creation_operations WHERE state = 'rejected'").unwrap(), NAME_TAKEN);
}

fn bundle_of(names: &[&str]) -> String {
    let presets: Vec<Value> = names.iter().map(|name| json!({ "displayName": name, "config": { "format": "png", "originalHandling": "keep" } })).collect();
    json!({ "operationType": "convert", "presets": presets }).to_string()
}

fn import(db: &mut Db, ticket: &Claims, bundle: &str) -> Completion {
    deliver(db, ticket, &|w: &Write<'_>| {
        Ok(w.import_presets(Type::Convert, bundle, ticket)?.map(|batch| {
            let id = batch.id;
            (Entity::PresetImport(batch), id)
        }))
    })
}

/// The names of what an import made, as its read tells them.
fn members(db: &Db, ticket: &Claims) -> (Value, Vec<String>) {
    let mut told = records(|out| db.store.browse_created_presets(out, &[ticket.operation_id().to_owned()]));
    let head = told.remove(0);
    (head, told.iter().map(|record| record[3].as_str().unwrap().to_owned()).collect())
}

#[test]
fn an_import_numbers_taken_names_and_its_batch_keeps_only_its_own() {
    let mut db = Db::new();
    add(&mut db, Type::Convert, "Taken", PNG);
    add(&mut db, Type::Convert, "a (1)", PNG);
    add(&mut db, Type::Watermark, "Free", "{}");
    let ticket = issued(&db, 'a', Kind::PresetImport(Type::Convert));
    let bundle = bundle_of(&["taken", "A", "a", "Free", "a", "É", "é", "a (1)", "TAKEN (1)"]);
    let Completion::Committed(entity) = import(&mut db, &ticket, &bundle) else { panic!("not committed") };
    assert_eq!(entity.json(), json!({ "id": 1, "operation_type": "convert", "imported": 9, "renamed": 5 }));
    let expected = ["taken (1)", "A", "a (2)", "Free", "a (3)", "É", "é", "a (1) (1)", "TAKEN (1) (1)"];
    let (head, names) = members(&db, &ticket);
    assert_eq!(head, json!([tag::CREATED, ticket.operation_id(), "convert", 9, 5]));
    assert_eq!(names, expected);
    assert_eq!(db.text("SELECT result_refs FROM creation_operations").unwrap(), format!(r#"[{{"kind":"processing_preset_import","id":1,"key":"{}"}}]"#, ticket.operation_id()));

    // A replay keeps the counts; a deleted member leaves, and another preset
    // under its id and name is none.
    let last = db.number("SELECT MAX(id) FROM processing_presets");
    let name = db.text(&format!("SELECT display_name FROM processing_presets WHERE id = {last}")).unwrap();
    db.write(|w| w.delete_preset(last)).unwrap();
    assert_eq!(add(&mut db, Type::Convert, &name, PNG).id, last);
    assert_eq!(replayed(import(&mut db, &ticket, &bundle)), Resolved::Available(entity));
    let (head, names) = members(&db, &ticket);
    assert_eq!((head[3].clone(), names), (json!(9), expected[..8].iter().map(|name| (*name).to_owned()).collect()));
}

#[test]
fn an_empty_bundle_is_one_empty_batch_and_a_refused_one_nothing() {
    let mut db = Db::new();
    let ticket = issued(&db, 'a', Kind::PresetImport(Type::Convert));
    let Completion::Committed(entity) = import(&mut db, &ticket, &bundle_of(&[])) else { panic!("not committed") };
    assert_eq!((entity.json()["imported"].clone(), members(&db, &ticket).1.len()), (json!(0), 0));
    for (digit, bundle, message) in [
        ('b', bundle_of(&["Good", " "]), "Preset display name is invalid."),
        ('c', r#"{"operationType":"watermark","presets":[]}"#.to_owned(), "The preset bundle belongs to a different processing type."),
    ] {
        let ticket = issued(&db, digit, Kind::PresetImport(Type::Convert));
        let Completion::Rejected(refusal) = import(&mut db, &ticket, &bundle) else { panic!("not rejected") };
        assert_eq!((refusal.code, refusal.fields[0].field, refusal.fields[0].message.as_str()), (BUNDLE_INVALID, "presets", message));
    }
    assert_eq!((count(&db, "processing_presets"), count(&db, "processing_preset_import_batches")), (0, 1));
}

/// Any failure part-way leaves nothing, and the operation accepted.
#[test]
fn an_import_that_fails_part_way_writes_nothing_and_may_run_again() {
    let mut db = Db::new();
    let ticket = issued(&db, 'a', Kind::PresetImport(Type::Convert));
    let fingerprint = Fingerprint::new(1, FP).unwrap();
    db.write(|w| w.admit_keyed_creation(&ticket, &fingerprint));
    db.conn()
        .execute_batch(
            "CREATE TRIGGER broken BEFORE INSERT ON processing_preset_import_batch_presets WHEN NEW.position = 2
             BEGIN SELECT RAISE(ABORT, 'broken'); END",
        )
        .unwrap();
    let bundle = bundle_of(&["A", "B", "C"]);
    let attempt = db.store.write(|w| {
        w.complete_keyed_creation(&ticket, &fingerprint, |w| {
            Ok(w.import_presets(Type::Convert, &bundle, &ticket)?.map(|batch| (Entity::PresetImport(batch), 1)))
        })
    });
    assert!(attempt.is_err(), "{attempt:?}");
    assert_eq!((count(&db, "processing_presets"), count(&db, "processing_preset_import_batches")), (0, 0));
    assert_eq!(db.text("SELECT state FROM creation_operations").unwrap(), "accepted");
    db.conn().execute_batch("DROP TRIGGER broken").unwrap();
    assert!(matches!(import(&mut db, &ticket, &bundle), Completion::Committed(_)));
    assert_eq!(members(&db, &ticket).1, ["A", "B", "C"]);
}

/// As many presets as one request can carry, all of one name.
#[test]
fn a_bundle_as_large_as_a_request_is_imported_in_one_transaction() {
    let mut db = Db::new();
    let ticket = issued(&db, 'a', Kind::PresetImport(Type::Watermark));
    let presets = vec![r#"{"config":{},"displayName":"a"}"#; 3_200].join(",");
    let bundle = format!(r#"{{"operationType":"watermark","presets":[{presets}]}}"#);
    assert!(bundle.len() > 102_000);
    let begun = std::time::Instant::now();
    let completion = deliver(&mut db, &ticket, &|w: &Write<'_>| {
        Ok(w.import_presets(Type::Watermark, &bundle, &ticket)?.map(|batch| (Entity::PresetImport(batch), 1)))
    });
    let Completion::Committed(Entity::PresetImport(batch)) = completion else { panic!("not committed") };
    println!("3200 presets in {:?}", begun.elapsed());
    assert_eq!((batch.imported, batch.renamed), (3_200, 3_199));
    let (_, names) = members(&db, &ticket);
    assert_eq!((names[0].as_str(), names[3_199].as_str()), ("a", "a (3199)"));
}

#[test]
fn the_catalogue_is_told_by_type_and_name_with_what_is_invalid() {
    let mut db = Db::new();
    add(&mut db, Type::WorkflowPrompt, "b", r#"{"positive":[{"type":"remove","text":"x"}]}"#);
    add(&mut db, Type::Convert, "c", PNG);
    let first = add(&mut db, Type::Convert, "B", PNG).id;
    db.conn().execute("UPDATE processing_presets SET config_json = 'x' WHERE id = ?1", [first]).unwrap();
    let every = records(|out| db.store.browse_presets(out, None));
    let shown: Vec<_> = every.iter().map(|record| (record[2].clone(), record[3].clone(), record[8].is_null())).collect();
    assert_eq!(shown, [(json!("convert"), json!("B"), true), (json!("convert"), json!("c"), false), (json!("workflow-prompt"), json!("b"), false)]);
    assert_eq!(every[2][8], json!(r#"{"positive":[{"type":"remove","text":"x"}],"negative":[]}"#));
    assert_eq!(records(|out| db.store.browse_presets(out, Some(Type::Convert))).len(), 2);
    assert_eq!(records(|out| db.store.browse_preset(out, first)).len(), 1);
    assert_eq!(records(|out| db.store.browse_preset(out, 99)).len(), 0);
}

/// Settings longer than a page of a read's result are told whole.
#[test]
fn long_settings_are_told_whole() {
    let mut db = Db::new();
    let long = "é\"".repeat(60_000);
    let config = json!({ "positive": [{ "type": "remove", "text": long }] }).to_string();
    add(&mut db, Type::WorkflowPrompt, "Long", &config);
    let told = records(|out| db.store.browse_presets(out, None));
    let (record, pieces) = told.split_last().unwrap();
    assert_eq!(record[8], json!([pieces.len()]));
    let text: String = pieces.iter().map(|piece| piece[0].as_str().unwrap()).collect();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["positive"][0]["text"], json!(long));
}

fn establish(db: &Db) -> bool {
    establish_reference(&mut db.conn(), GENERATION).unwrap()
}

#[test]
fn the_system_presets_are_established_once_for_their_version() {
    let mut db = Db::new();
    add(&mut db, Type::Convert, "webp 85 — move originals", PNG);
    add(&mut db, Type::Convert, "WebP 85 — Move Originals (creatorcrate)", PNG);
    db.conn().execute("INSERT INTO watermark_scale_maps (display_name, definition_json) VALUES ('Reference Watermark Scale Map', '{}')", []).unwrap();
    assert!(establish(&db));
    assert_eq!(db.number("SELECT COUNT(*) FROM processing_presets WHERE system_key IS NOT NULL"), 9);
    let named = |key: &str| db.text(&format!("SELECT display_name FROM processing_presets WHERE system_key = '{key}'"));
    assert_eq!(named("convert-webp-85-move-originals").unwrap(), "WebP 85 — Move Originals (CreatorCrate 2)");
    assert_eq!(named("workflow-general").unwrap(), "General");
    assert_eq!(
        db.text("SELECT display_name FROM watermark_scale_maps WHERE system_key = 'reference-watermark-scale-map'").unwrap(),
        "Reference Watermark Scale Map (CreatorCrate)"
    );
    // Every one is a preset this release understands, stored as it stores them.
    for preset in &reference::PRESETS {
        assert_eq!(stored_config(preset.kind, 1, preset.config, Order::Sorted).as_deref(), Some(preset.config), "{}", preset.system_key);
        assert!(text::canonical(preset.config).is_some());
    }
    assert!(presets::scale_map(text::accepts(reference::SCALE_MAP)).is_ok());

    // Established, they are the user's.
    db.conn().execute("DELETE FROM processing_presets WHERE system_key = 'workflow-general'", []).unwrap();
    assert!(!establish(&db));
    assert_eq!(count(&db, "processing_presets"), 10);
}

/// A database an earlier version of them was established in.
#[test]
fn a_later_version_gives_known_presets_its_settings_and_keeps_their_names() {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO app_meta (key, value) VALUES ('processing_presets.seed_version_1', '1');
             INSERT INTO processing_presets (id, operation_type, display_name, system_key, config_json, updated_at)
                 VALUES (41, 'convert', 'My own name', 'convert-webp-85-move-originals', '{\"format\":\"gif\",\"originalHandling\":\"move\",\"quality\":85}', 'before');",
        )
        .unwrap();
    assert!(establish(&db));
    assert_eq!(db.number("SELECT id FROM processing_presets WHERE display_name = 'My own name'"), 41);
    assert_eq!(db.text("SELECT config_json FROM processing_presets WHERE id = 41").unwrap(), r#"{"format":"webp","originalHandling":"move","quality":85}"#);
    assert_ne!(db.text("SELECT updated_at FROM processing_presets WHERE id = 41").unwrap(), "before");
    assert_eq!(count(&db, "processing_presets"), 9);

    // All of it or nothing: a failure leaves no marker, and it is tried again.
    let db = Db::new();
    db.conn()
        .execute_batch("CREATE TRIGGER broken BEFORE INSERT ON processing_presets WHEN NEW.system_key = 'workflow-rory' BEGIN SELECT RAISE(ABORT, 'broken'); END")
        .unwrap();
    assert!(establish_reference(&mut db.conn(), GENERATION).is_err());
    assert_eq!((count(&db, "processing_presets"), count(&db, "watermark_scale_maps")), (0, 0));
    db.conn().execute_batch("DROP TRIGGER broken").unwrap();
    assert!(matches!(establish_reference(&mut db.conn(), "0000"), Err(PersistenceError::GenerationMismatch)));
    assert!(establish(&db));
}
