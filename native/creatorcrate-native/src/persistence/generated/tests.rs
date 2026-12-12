//! Native generated registration against a real SQLite database with the
//! application's own schema (every `migrations/*.sql`) and the native
//! records, for the supported historical (version 1) and current (version 2)
//! Archive and Watermark rounds.

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::records::{Effect, ItemOutcome, ItemState, NewItem, NewOperation};
use crate::persistence::registration::RoundSettlement;
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const STORAGE_KEY: &str = "wm-00000000-0000-4000-8000-000000000003.png";

struct Fixture {
    _scratch: Scratch,
    path: std::path::PathBuf,
    store: Store,
}

impl Fixture {
    /// Project 7 with an enabled `wm` category (40), a source asset (5) at
    /// `Final/a.png` and the managed Watermark 3.
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let path = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images');
                 INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (40, 7, 'Watermarked', 'wm', 0, 1);
                 INSERT INTO assets (id, project_id, relative_path, filename, extension) VALUES (5, 7, 'Final/a.png', 'a.png', 'png');
                 INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
                     VALUES (3, 'logo', '{STORAGE_KEY}', '{}', 1, 1);",
                "1".repeat(64)
            ))
            .unwrap();
        let store = Store::open(&path).unwrap();
        Fixture {
            _scratch: scratch,
            path,
            store,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    /// An operation of `label` with its applied `items` fixed as round 1.
    fn round(&mut self, n: u8, label: &str, context: Value, items: &[(Effect, &str, Option<Value>)]) -> RegistrationRequest {
        let items: Vec<_> = items
            .iter()
            .map(|(effect, path, context)| (*effect, *path, context.as_ref().map(Value::to_string)))
            .collect();
        self.round_of(n, label, context, &items, |_| true)
    }

    /// [`Fixture::round`] of items whose contexts are given as their text,
    /// of which only those `member` names are applied: the others are
    /// items of the operation outside the round.
    fn round_of(
        &mut self,
        n: u8,
        label: &str,
        context: Value,
        items: &[(Effect, &str, Option<String>)],
        member: impl Fn(usize) -> bool,
    ) -> RegistrationRequest {
        let id = OperationId::parse(&format!("{n:032x}")).unwrap();
        self.store
            .write(|w| {
                w.insert_operation(&NewOperation {
                    id: id.clone(),
                    label: label.to_owned(),
                    project_id: Some(7),
                    root_label: "projects".to_owned(),
                    private_dir: format!("op-{n:032x}"),
                    registration_context: Some(context.to_string()),
                })?;
                w.advance(&id, Phase::Preparing, Phase::Executing)?;
                for (ordinal, (effect, path, context)) in items.iter().enumerate() {
                    let applied = member(ordinal);
                    let ordinal = ordinal as u32;
                    w.insert_item(
                        &id,
                        &NewItem {
                            ordinal,
                            effect: *effect,
                            path: (*path).to_owned(),
                            source_path: None,
                            registration_context: context.clone(),
                        },
                    )?;
                    if !applied {
                        continue;
                    }
                    w.record_item(
                        &id,
                        ordinal,
                        &ItemOutcome {
                            state: ItemState::Applied,
                            stage_name: None,
                            stage_length: None,
                            retained_slot: None,
                            retained_kind: None,
                            pending: false,
                            detail: None,
                        },
                    )?;
                }
                Ok(w.issue_registration(&id)?.expect("an eligible round"))
            })
            .unwrap()
    }

    fn phase(&self, request: &RegistrationRequest) -> Phase {
        self.store.operation(&request.operation_id).unwrap().unwrap().phase
    }

    fn receipts(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM native_registration_receipts", [], |row| row.get(0))
            .unwrap()
    }

    fn count(&self, sql: impl AsRef<str>) -> i64 {
        self.conn().query_row(sql.as_ref(), [], |row| row.get(0)).unwrap()
    }

    /// `(round, permit, reason)` of every recorded refusal.
    fn refusals(&self) -> Vec<(u32, String, String)> {
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT registration_round, permit_token, reason FROM native_registration_refusals ORDER BY rowid")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn sha(c: char) -> String {
    c.to_string().repeat(64)
}

/// The facts an operation records with a published item (`generated::create`).
fn facts(plan: Value, authorization: Option<Value>, digest: &str, size: u64) -> Value {
    let mut facts = json!({
        "plan": plan,
        "sha256": digest,
        "size_bytes": size,
        "modified": { "seconds": 1_700_000_000, "nanoseconds": 123_456_789 },
        "provenance": "v1:66:77:1700000000123456789",
    });
    if let Some(authorization) = authorization {
        facts["authorization"] = authorization;
    }
    facts
}

const MODIFIED: &str = "2023-11-14T22:13:20.123Z";
const ARCHIVES_V2: fn() -> Value = || json!({ "operation": "archives", "version": 2 });

fn archive_authorization(artifact: Value, comic: Option<Value>) -> Value {
    let mut archive = json!({ "kind": "cbz", "artifact": artifact });
    if let Some(comic) = comic {
        archive["comic"] = comic;
    }
    json!({ "archive": archive })
}

fn watermark_authorization(destination: Value) -> Value {
    json!({ "watermark": {
        "watermark": { "id": 3, "storage_key": STORAGE_KEY },
        "mode": "custom",
        "variant": "unresized",
        "source": { "id": 5, "path": "Final/a.png" },
        "category": 40,
        "nested_path": "",
        "destination": destination,
    }})
}

/// A version 2 Archive round inserts its artifact, writes its receipt and
/// settles in one transaction; the same request again registers nothing more
/// and reports the committed receipt (replay after a lost confirmation).
#[test]
fn a_current_archive_round_commits_its_rows_with_its_receipt_and_replays_exactly() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);

    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert_eq!(decided, Registered::Committed { reply: committed_reply(1, 1), replayed: false });
    assert_eq!(fx.phase(&request), Phase::Cleanup);
    let row: (String, String, String, i64, Option<String>, String) = fx
        .conn()
        .query_row(
            "SELECT kind, generated_by, generated_mode, size_bytes, output_provenance, sha256
             FROM generated_artifacts WHERE project_id = 7 AND relative_path = ?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        ("cbz".to_owned(), "archives".to_owned(), "standalone".to_owned(), 10, Some("v1:66:77:1700000000123456789".to_owned()), sha('a'))
    );

    // Replays: the records establish the committed decision.
    for next in [Phase::Cleanup, Phase::Attention] {
        let replayed = fx.store.register_generated(&request, next).unwrap();
        assert!(matches!(replayed, Registered::Committed { replayed: true, .. }), "{replayed:?}");
    }
    assert_eq!(fx.phase(&request), Phase::Cleanup);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 1);
    assert_eq!(fx.receipts(), 1);
}

/// A commit whose confirmation is lost is recovered from the records, not
/// repeated, and not taken for a failure or a refusal.
#[test]
fn a_lost_confirmation_is_recovered_from_the_records() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    fx.store.lose_confirmations(&[true]);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert!(matches!(decided, Registered::Committed { replayed: true, .. }), "{decided:?}");
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 1);
    assert_eq!(fx.receipts(), 1);
    assert_eq!(fx.phase(&request), Phase::Cleanup);
}

/// A replacement updates only the owned row planning read, with its comic
/// companion in the same transaction; a row that changed meanwhile refuses
/// the whole round, rolling back what it wrote, with no receipt, and moves it
/// to `attention`; a refusal is then reported again from the records.
#[test]
fn a_stale_catalogue_refuses_the_whole_round_and_commits_nothing_of_it() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute_batch(&format!(
            "INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
                 VALUES (101, 7, 'out/a.cbz', 'cbz', 'archives', 'standalone', '{a}', 1),
                        (102, 7, 'out/b.cbz', 'cbz', 'archives', 'standalone', '{a}', 1);
             INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, source_generation)
                 VALUES (300, 7, 'out/a.cbz', 'a.cbz', 'cbz', 1, 4);",
            a = sha('a')
        ))
        .unwrap();
    let owned = |id: i64| json!({ "id": id, "sha256": sha('a'), "output_provenance": null });
    let item = |path: &str, id: i64, comic: Value| {
        facts(json!({ "relativePath": path }), Some(archive_authorization(owned(id), Some(comic))), &sha('b'), 20)
    };
    let items = [
        (Effect::Capture, "out/a.cbz", Some(json!({ "superseded": "dispose_file" }))),
        (Effect::Replace, "out/a.cbz", Some(item("out/a.cbz", 101, json!(300)))),
        (Effect::Capture, "out/b.cbz", Some(json!({ "superseded": "dispose_file" }))),
        (Effect::Replace, "out/b.cbz", Some(item("out/b.cbz", 102, Value::Null))),
    ];
    // The second artifact was replaced by something else meanwhile.
    fx.conn()
        .execute("UPDATE generated_artifacts SET sha256 = ?1 WHERE id = 102", [sha('c')])
        .unwrap();
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &items);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    let Registered::Refused(why) = decided else { panic!("{decided:?}") };
    assert!(why.contains("did not match its admitted authorization"), "{why}");
    assert_eq!(fx.phase(&request), Phase::Attention);
    assert_eq!(fx.receipts(), 0);
    // REG-02: the refusal is recorded with the round's settlement, under its
    // round and permit, with its reason.
    assert_eq!(fx.refusals(), [(request.round, request.permit_token.clone(), why.clone())]);
    // Nothing of the first archive or its comic was kept.
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts WHERE sha256 = '".to_owned() + &sha('b') + "'"), 0);
    assert_eq!(fx.count("SELECT source_generation FROM assets WHERE id = 300"), 4);
    // Replayed exactly from the record: the same reason, recorded once.
    let again = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert_eq!(again, Registered::Refused(why.clone()));
    assert_eq!(fx.phase(&request), Phase::Attention);
    assert_eq!(fx.refusals().len(), 1);
    // Another permit is not the round's authority, and changes nothing.
    let foreign = RegistrationRequest { permit_token: "f".repeat(32), ..request.clone() };
    assert!(matches!(fx.store.register_generated(&foreign, Phase::Cleanup), Err(PersistenceError::Conflict(_))));
    assert_eq!(fx.store.write(|w| w.reattempt_standing(&request.operation_id)).unwrap(), Reattempt::Ineligible(Standing::Refused(why.clone())));

    // The recovery decision to retry requests the same round, removing its
    // refusal in the same transaction; with the catalogue as planned it
    // commits both archives and the comic at once.
    fx.conn()
        .execute("UPDATE generated_artifacts SET sha256 = ?1 WHERE id = 102", [sha('a')])
        .unwrap();
    assert_eq!(fx.store.write(|w| w.retry_registration(&request.operation_id)).unwrap(), request);
    assert!(fx.refusals().is_empty());
    assert_eq!(fx.phase(&request), Phase::Registering);
    assert_eq!(fx.store.write(|w| w.registration_standing(&request)).unwrap(), Standing::Registering);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert!(matches!(decided, Registered::Committed { replayed: false, .. }), "{decided:?}");
    assert!(fx.refusals().is_empty());
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts WHERE sha256 = '".to_owned() + &sha('b') + "'"), 2);
    let comic: (i64, i64, String) = fx
        .conn()
        .query_row("SELECT source_generation, size_bytes, modified_at FROM assets WHERE id = 300", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(comic, (5, 20, MODIFIED.to_owned()));
}

/// A destination another row holds is a business refusal (the catalogue's
/// uniqueness), never an infrastructure failure.
#[test]
fn a_catalogue_constraint_is_a_business_refusal() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute(
            "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
             VALUES (7, 'out/set.zip', 'zip', 'archives', ?1, 1)",
            [sha('f')],
        )
        .unwrap();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    let Registered::Refused(why) = decided else { panic!("{decided:?}") };
    assert!(why.contains("catalogue refused"), "{why}");
    assert_eq!(fx.phase(&request), Phase::Attention);
}

/// Version 2 Watermark: a new output row and the update of the owned row
/// planning read, both attributed to the managed Watermark while it exists;
/// once it is deleted, a later round records no reference, never another
/// Watermark that reused its identifier.
#[test]
fn current_watermark_rounds_insert_and_update_under_their_authorization() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute(
            "INSERT INTO assets (id, project_id, relative_path, filename, category_id, nested_path, generated_by,
                 generated_source_asset_id, generated_source_relative_path, generated_mode, generated_variant,
                 generated_output_sha256, generated_watermark_id, source_generation)
             VALUES (602, 7, 'wm/a_lq_wm.webp', 'old', 40, '', 'watermark', 5, 'Final/a.png', 'custom', 'unresized', ?1, 3, 7)",
            [sha('d')],
        )
        .unwrap();
    let context = json!({ "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" });
    let destination = json!({
        "id": 602, "generated_source_asset_id": 5, "generated_source_relative_path": "Final/a.png",
        "generated_mode": "custom", "generated_variant": "unresized", "generated_output_sha256": sha('d'),
        "generated_watermark_id": 3, "generated_output_provenance": null,
    });
    let plan = |path: &str, filename: &str, extension: &str| {
        json!({ "relativePath": path, "filename": filename, "extension": extension })
    };
    let items = [
        (
            Effect::Publish,
            "wm/a_wm.png",
            Some(facts(plan("wm/a_wm.png", "a_wm.png", "png"), Some(watermark_authorization(Value::Null)), &sha('e'), 11)),
        ),
        (Effect::Capture, "wm/a_lq_wm.webp", Some(json!({ "superseded": "dispose_file" }))),
        (
            Effect::Replace,
            "wm/a_lq_wm.webp",
            Some(facts(plan("wm/a_lq_wm.webp", "a_lq_wm.webp", "webp"), Some(watermark_authorization(destination)), &sha('f'), 12)),
        ),
    ];
    let request = fx.round(1, WATERMARK_LABEL, context.clone(), &items);
    // Facts at admission: a category disabled since then withdraws nothing.
    fx.conn()
        .execute("UPDATE project_asset_categories SET enabled = 0 WHERE id = 40", [])
        .unwrap();
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert_eq!(decided, Registered::Committed { reply: committed_reply(2, 2), replayed: false });
    type Row = (String, String, Option<i64>, String, Option<i64>, i64, i64, Option<i64>, String);
    let row = |path: &str| -> Row {
        fx.conn()
            .query_row(
                "SELECT mime_type, generated_output_sha256, generated_watermark_id, modified_at, source_animated,
                        source_generation, size_bytes, category_id, generated_variant
                 FROM assets WHERE relative_path = ?1",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .unwrap()
    };
    assert_eq!(
        row("wm/a_wm.png"),
        ("image/png".to_owned(), sha('e'), Some(3), MODIFIED.to_owned(), None, 0, 11, Some(40), "unresized".to_owned())
    );
    assert_eq!(
        row("wm/a_lq_wm.webp"),
        ("image/webp".to_owned(), sha('f'), Some(3), MODIFIED.to_owned(), Some(0), 8, 12, Some(40), "unresized".to_owned())
    );

    // The Watermark is deleted and its identifier reused by another one.
    fx.conn()
        .execute_batch(&format!(
            "DELETE FROM watermarks WHERE id = 3;
             INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
                 VALUES (3, 'other', 'wm-other.png', '{}', 1, 1);",
            "2".repeat(64)
        ))
        .unwrap();
    let items = [(
        Effect::Publish,
        "wm/b_wm.png",
        Some(facts(plan("wm/b_wm.png", "b_wm.png", "png"), Some(watermark_authorization(Value::Null)), &sha('a'), 13)),
    )];
    let request = fx.round(2, WATERMARK_LABEL, context, &items);
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    let added: Option<i64> = fx.conn().query_row("SELECT generated_watermark_id FROM assets WHERE relative_path = 'wm/b_wm.png'", [], |r| r.get(0)).unwrap();
    assert_eq!(added, None);
}

/// Historical version 1 rounds keep their own semantics: a Watermark
/// replacement matches the destination row's complete recorded source
/// authority, and an Archive's comic companion its captured source state.
#[test]
fn historical_rounds_keep_their_recorded_expectations() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute_batch(&format!(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at,
                 category_id, nested_path, generated_by, generated_source_asset_id, generated_source_relative_path,
                 generated_mode, generated_variant, generated_output_sha256, generated_watermark_id, source_generation)
                 VALUES (602, 7, 'wm/a_wm.png', 'a_wm.png', 'png', 9, '2020-01-01T00:00:00.000Z', 40, '', 'watermark',
                         5, 'Final/a.png', 'custom', 'single', '{d}', 3, 2);
             INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
                 VALUES (101, 7, 'out/a.cbz', 'cbz', 'archives', 'standalone', '{a}', 1);
             INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, source_generation)
                 VALUES (300, 7, 'out/a.cbz', 'a.cbz', 'cbz', 1, NULL, 4);",
            d = sha('d'),
            a = sha('a')
        ))
        .unwrap();
    let destination = |generation: i64| json!({
        "id": 602, "generated_source_asset_id": 5, "generated_source_relative_path": "Final/a.png",
        "generated_mode": "custom", "generated_variant": "single", "generated_output_sha256": sha('d'),
        "generated_watermark_id": 3, "provenance": null, "extension": "png", "size_bytes": 9,
        "modified_at": "2020-01-01T00:00:00.000Z", "is_present": 1, "source_animated": null,
        "source_generation": generation,
    });
    let watermark = |generation: i64| {
        let plan = json!({
            "relativePath": "wm/a_wm.png", "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
            "filename": "a_wm.png", "extension": "png", "categoryId": 40, "nestedPath": "",
            "variant": "single", "destination": destination(generation),
        });
        vec![
            (Effect::Capture, "wm/a_wm.png", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "wm/a_wm.png", Some(facts(plan, None, &sha('e'), 11))),
        ]
    };
    let context = json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" });
    // A source generation planning did not read: refused, nothing kept.
    let request = fx.round(1, WATERMARK_LABEL, context.clone(), &watermark(1));
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Refused(_)));
    assert_eq!(fx.count("SELECT source_generation FROM assets WHERE id = 602"), 2);
    let request = fx.round(2, WATERMARK_LABEL, context, &watermark(2));
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    let updated: (String, i64, Option<i64>) = fx
        .conn()
        .query_row(
            "SELECT generated_output_sha256, source_generation, generated_watermark_id FROM assets WHERE id = 602",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(updated, (sha('e'), 3, Some(3)));

    // A historical Archive with its captured comic source state.
    let comic = |generation: i64| json!({
        "assetId": 300, "relativePath": "out/a.cbz", "expectedExtension": "cbz",
        "expectedSourceGeneration": generation, "expectedSizeBytes": 1, "expectedModifiedAt": null,
        "expectedIsPresent": true, "expectedSourceAnimated": null,
    });
    let archive = |generation: i64| {
        let plan = json!({
            "relativePath": "out/a.cbz", "kind": "cbz",
            "artifact": { "id": 101, "sha256": sha('a'), "output_provenance": null },
            "comicSourceUpdate": comic(generation),
        });
        vec![
            (Effect::Capture, "out/a.cbz", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "out/a.cbz", Some(facts(plan, None, &sha('b'), 20))),
        ]
    };
    let historical = json!({ "operation": "archives", "version": 1 });
    let request = fx.round(3, ARCHIVE_LABEL, historical.clone(), &archive(9));
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Refused(_)));
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts WHERE sha256 = '".to_owned() + &sha('b') + "'"), 0);
    let request = fx.round(4, ARCHIVE_LABEL, historical, &archive(4));
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts WHERE id = 101 AND sha256 = '".to_owned() + &sha('b') + "'"), 1);
    assert_eq!(fx.count("SELECT source_generation FROM assets WHERE id = 300"), 5);
}

/// A receipt committed earlier (by the application's own transaction, as
/// before registration moved here) settles the round directly, without
/// registering anything; a receipt under another permit is contradictory
/// evidence, and a request for another round, permit or generation is
/// invalid authority: neither is a refusal, and nothing changes.
#[test]
fn existing_receipts_and_invalid_authority_are_never_registered_again() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context.clone()))]);
    fx.conn()
        .execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, 1, ?2, '{}', 1)",
            [request.operation_id.as_str(), request.permit_token.as_str()],
        )
        .unwrap();
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert_eq!(decided, Registered::Committed { reply: "{}".to_owned(), replayed: true });
    assert_eq!(fx.phase(&request), Phase::Cleanup);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0);

    let other = fx.round(2, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    let invalid = [
        RegistrationRequest { round: 2, ..other.clone() },
        RegistrationRequest { permit_token: "f".repeat(32), ..other.clone() },
        RegistrationRequest { generation: "e".repeat(32), ..other.clone() },
    ];
    for request in &invalid {
        let refused = fx.store.register_generated(request, Phase::Cleanup);
        assert!(matches!(refused, Err(PersistenceError::Conflict(_) | PersistenceError::GenerationMismatch)), "{refused:?}");
    }
    fx.conn()
        .execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, 1, ?2, '{}', 1)",
            [other.operation_id.as_str(), "f".repeat(32).as_str()],
        )
        .unwrap();
    assert!(matches!(fx.store.register_generated(&other, Phase::Cleanup), Err(PersistenceError::Conflict(_))));
    assert_eq!(fx.phase(&other), Phase::Registering);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0);
    assert_eq!(GENERATION, fx.store.generation());
}

/// Another connection holding the database is infrastructure contention:
/// an error, the round still `registering` with nothing written, and the
/// same request commits once the database is available.
#[test]
fn contention_is_an_error_never_a_refusal_and_the_round_stays_due() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    let mut prompt = Store::open_writer(&fx.path, GENERATION).unwrap();
    let holder = fx.conn();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let failed = prompt.register_generated(&request, Phase::Cleanup);
    assert!(matches!(&failed, Err(error) if error.class() == crate::persistence::Failure::Contention), "{failed:?}");
    holder.execute_batch("ROLLBACK").unwrap();
    assert_eq!(fx.phase(&request), Phase::Registering);
    assert_eq!(fx.receipts(), 0);
    assert!(matches!(prompt.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
}

/// A round whose context is not a supported registration of its label is
/// refused; an operation of another label is never registered here.
#[test]
fn unsupported_rounds_are_refused_and_other_labels_are_not_generated() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let mismatched = facts(json!({ "relativePath": "elsewhere.zip" }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    for (n, operation, item) in [
        (1, json!({ "operation": "archives", "version": 3 }), context.clone()),
        (2, json!({ "operation": "watermark", "version": 2 }), context.clone()),
        (3, ARCHIVES_V2(), mismatched),
    ] {
        let request = fx.round(n, ARCHIVE_LABEL, operation, &[(Effect::Publish, path, Some(item))]);
        let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
        assert!(matches!(decided, Registered::Refused(_)), "{decided:?}");
    }
    let request = fx.round(4, "Delete category", ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup), Err(PersistenceError::Conflict(_))));
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0);
    let receipt: Option<i64> = fx
        .conn()
        .query_row("SELECT 1 FROM native_registration_receipts", [], |row| row.get(0))
        .optional()
        .unwrap();
    assert_eq!(receipt, None);
    let _ = RoundSettlement::Uncommitted;
}

/// The asset row's category reference is a deferred foreign key, checked
/// only at COMMIT. A commit SQLite rejects for it leaves the transaction
/// open, and its rollback establishes that nothing committed: the attempt is
/// known unapplied (a persistent failure, never a refusal or an uncertain
/// commit), and nothing it wrote survives, neither business rows nor the
/// receipt nor the round's settlement. The connection stays usable.
#[test]
fn a_commit_rejected_by_a_deferred_constraint_is_known_unapplied() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(1, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    let attempted = fx.store.attempt(|w| {
        let registered = w.register_generated(&request, Phase::Cleanup)?;
        // A statement of the same transaction that only the commit's
        // deferred check refuses.
        w.conn.execute(
            "INSERT INTO assets (project_id, category_id, relative_path, filename) VALUES (7, 999, 'orphan.png', 'orphan.png')",
            [],
        )?;
        Ok(registered)
    });
    let Attempted::NotCommitted(error) = attempted else {
        panic!("a deferred constraint at the commit is known unapplied: {attempted:?}")
    };
    assert_eq!(error.class(), crate::persistence::Failure::Persistent, "{error}");
    assert_eq!(error.to_string().contains("FOREIGN KEY"), true, "{error}");
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0);
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE relative_path = 'orphan.png'"), 0);
    assert_eq!(fx.receipts(), 0);
    assert_eq!(fx.phase(&request), Phase::Registering);
    // The connection is no longer in a transaction: the same request commits.
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { replayed: false, .. }));
    assert_eq!(fx.receipts(), 1);
}

/// A Watermark output whose category no longer exists, version 2 or
/// historical, is the business precondition its deferred reference would
/// otherwise only fail at the commit: refused in the transaction, with
/// nothing written, never left to an unclassifiable commit failure. So is a
/// project that no longer exists.
#[test]
fn a_missing_category_or_project_is_a_business_refusal() {
    let mut fx = Fixture::new();
    fx.conn().execute("DELETE FROM project_asset_categories WHERE id = 40", []).unwrap();
    let plan = json!({ "relativePath": "wm/a_wm.png", "filename": "a_wm.png", "extension": "png" });
    let items = [(Effect::Publish, "wm/a_wm.png", Some(facts(plan, Some(watermark_authorization(Value::Null)), &sha('e'), 11)))];
    let context = json!({ "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" });
    let request = fx.round(1, WATERMARK_LABEL, context, &items);
    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("a missing category is refused")
    };
    assert!(why.contains("category no longer exists"), "{why}");
    assert_eq!((fx.receipts(), fx.phase(&request)), (0, Phase::Attention));
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE relative_path = 'wm/a_wm.png'"), 0);

    let historical_plan = json!({
        "relativePath": "wm/b_wm.png", "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
        "filename": "b_wm.png", "extension": "png", "categoryId": 40, "nestedPath": "", "variant": "single",
    });
    let items = [(Effect::Publish, "wm/b_wm.png", Some(facts(historical_plan, None, &sha('e'), 11)))];
    let context = json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" });
    let request = fx.round(2, WATERMARK_LABEL, context, &items);
    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("a historical output of a missing category is refused")
    };
    assert!(why.contains("category no longer exists"), "{why}");
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE relative_path = 'wm/b_wm.png'"), 0);

    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let request = fx.round(3, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))]);
    fx.conn().execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM projects WHERE id = 7;").unwrap();
    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("a missing project is refused")
    };
    assert!(why.contains("project no longer exists"), "{why}");
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0);
}

/// Only a destination another row holds is a business refusal among the
/// catalogue's constraints: any other constraint the statements meet (a
/// check here) is an error that leaves the round unsettled, never a
/// decision about it.
#[test]
fn other_constraints_are_errors_never_refusals() {
    let mut fx = Fixture::new();
    let decided = fx.store.write(|w| {
        w.refusing(w.conn.execute(
            "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
             VALUES (7, 'x.zip', 'zip', 'archives', ?1, -1)",
            [sha('a')],
        ))
    });
    assert!(matches!(&decided, Err(PersistenceError::Sqlite(_))), "{decided:?}");
    fx.conn()
        .execute(
            "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
             VALUES (7, 'x.zip', 'zip', 'archives', ?1, 1)",
            [sha('a')],
        )
        .unwrap();
    let decided = fx
        .store
        .write(|w| {
            w.refusing(w.conn.execute(
                "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
                 VALUES (7, 'x.zip', 'zip', 'archives', ?1, 1)",
                [sha('b')],
            ))
        })
        .unwrap();
    assert!(matches!(&decided, Err(why) if why.contains("held by another row")), "{decided:?}");
}

/// Historical version 1 insertions, not only replacements: an Archive with
/// no recorded artifact inserts its row, and a Watermark with no recorded
/// destination inserts its asset row under its existing category.
#[test]
fn historical_rounds_insert_new_rows() {
    let mut fx = Fixture::new();
    let archive = json!({ "relativePath": "out/new.cbz", "kind": "cbz" });
    let request = fx.round(
        1,
        ARCHIVE_LABEL,
        json!({ "operation": "archives", "version": 1 }),
        &[(Effect::Publish, "out/new.cbz", Some(facts(archive, None, &sha('b'), 20)))],
    );
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    let row: (String, String, i64) = fx
        .conn()
        .query_row(
            "SELECT kind, generated_by, size_bytes FROM generated_artifacts WHERE relative_path = 'out/new.cbz'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("cbz".to_owned(), "archives".to_owned(), 20));

    let plan = json!({
        "relativePath": "wm/c_wm.png", "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
        "filename": "c_wm.png", "extension": "png", "categoryId": 40, "nestedPath": "", "variant": "single",
    });
    let request = fx.round(
        2,
        WATERMARK_LABEL,
        json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" }),
        &[(Effect::Publish, "wm/c_wm.png", Some(facts(plan, None, &sha('c'), 12)))],
    );
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    let row: (Option<i64>, String, String, i64, String) = fx
        .conn()
        .query_row(
            "SELECT category_id, generated_by, generated_output_sha256, generated_watermark_id, modified_at
             FROM assets WHERE relative_path = 'wm/c_wm.png'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(row, (Some(40), "watermark".to_owned(), sha('c'), 3, MODIFIED.to_owned()));
}

#[test]
fn modification_times_round_to_milliseconds_as_the_catalogue_records_them() {
    let at = |seconds: i64, nanoseconds: i64| modified_at(&json!({ "seconds": seconds, "nanoseconds": nanoseconds }));
    assert_eq!(at(1_700_000_000, 123_456_789).as_deref(), Some(MODIFIED));
    assert_eq!(at(0, 500_000).as_deref(), Some("1970-01-01T00:00:00.001Z"));
    assert_eq!(at(0, 499_999).as_deref(), Some("1970-01-01T00:00:00.000Z"));
    assert_eq!(at(-1, 0).as_deref(), Some("1969-12-31T23:59:59.000Z"));
    assert_eq!(at(951_782_400, 0).as_deref(), Some("2000-02-29T00:00:00.000Z"));
    assert_eq!(at(253_402_300_800, 0).as_deref(), Some("+010000-01-01T00:00:00.000Z"));
    assert_eq!(at(0, 1_000_000_000), None);
    // As the scanner records the same files (Node.js 24 on Linux, DBF-P1-E2
    // `f3-mtime-probe.log`): at current epochs a time just below a half
    // millisecond rounds up in its double-precision arithmetic.
    assert_eq!(at(1_700_000_000, 499_877).as_deref(), Some("2023-11-14T22:13:20.000Z"));
    assert_eq!(at(1_700_000_000, 499_878).as_deref(), Some("2023-11-14T22:13:20.001Z"));
    assert_eq!(at(1_700_000_000, 499_999).as_deref(), Some("2023-11-14T22:13:20.001Z"));
    assert_eq!(at(1_700_000_000, 500_000).as_deref(), Some("2023-11-14T22:13:20.001Z"));
    assert_eq!(at(1_767_225_600, 499_878).as_deref(), Some("2026-01-01T00:00:00.001Z"));
    assert_eq!(at(1_767_225_600, 999_499_878).as_deref(), Some("2026-01-01T00:00:01.000Z"));
    assert_eq!(at(-2, 999_500_001).as_deref(), Some("1969-12-31T23:59:59.000Z"));
    assert!(is_provenance("v1:0:1:0") && !is_provenance("v1:0:0:1") && !is_provenance("v1:01:1:1"));
}

/// E2-R1 F3: every row of a historical Watermark round references its
/// managed Watermark through an immediate foreign key. A Watermark deleted
/// since the round was fixed is the business precondition that reference
/// enforces: the round is refused in its transaction, nothing written and no
/// receipt, never failed by the constraint, which no later attempt could
/// pass. The constraint itself stays an error, never a refusal.
#[test]
fn a_historical_watermark_round_whose_watermark_is_gone_is_refused() {
    let mut fx = Fixture::new();
    let plan = json!({
        "relativePath": "wm/d_wm.png", "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
        "filename": "d_wm.png", "extension": "png", "categoryId": 40, "nestedPath": "", "variant": "single",
    });
    let request = fx.round(
        1,
        WATERMARK_LABEL,
        json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" }),
        &[(Effect::Publish, "wm/d_wm.png", Some(facts(plan, None, &sha('d'), 12)))],
    );
    fx.conn().execute("DELETE FROM watermarks WHERE id = 3", []).unwrap();
    // Without the precondition the reference fails as a constraint, which
    // is an error of the transaction, not a decision.
    let constraint = fx.store.write(|w| {
        w.refusing(w.conn.execute(
            "INSERT INTO assets (project_id, relative_path, filename, extension, generated_watermark_id)
             VALUES (7, 'wm/x.png', 'x.png', 'png', 3)",
            [],
        ))
    });
    assert!(matches!(&constraint, Err(PersistenceError::Sqlite(_))), "{constraint:?}");

    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("a historical round whose Watermark is gone is refused")
    };
    assert!(why.contains("managed Watermark its outputs reference no longer exists"), "{why}");
    assert_eq!((fx.receipts(), fx.phase(&request)), (0, Phase::Attention));
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE generated_by = 'watermark'"), 0);
}

/// The standing of a request is read from the records, typed: the round
/// being registered, or committed under its permit with its reply; a round
/// refused under its permit with its recorded reason; another generation, or
/// another round, permit, operation or label, is unauthorized, each of its
/// own authority; a receipt under another permit, or a current round with no
/// receipt in a phase only a receipt leads to, contradicts the request.
/// Reading it changes nothing.
#[test]
fn the_standing_of_a_request_is_read_from_the_records() {
    let mut fx = Fixture::new();
    let path = "out/set.zip";
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let round = |fx: &mut Fixture, n: u8| fx.round(n, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context.clone()))]);
    let standing = |fx: &mut Fixture, request: &RegistrationRequest| fx.store.write(|w| w.registration_standing(request)).unwrap();

    let request = round(&mut fx, 1);
    assert_eq!(standing(&mut fx, &request), Standing::Registering);
    // E2C2-R1 F3: a retired generation is told apart from the operation's
    // own authority.
    for (invalid, expected) in [
        (RegistrationRequest { round: 2, ..request.clone() }, Authority::Operation),
        (RegistrationRequest { permit_token: "f".repeat(32), ..request.clone() }, Authority::Operation),
        (RegistrationRequest { generation: "e".repeat(32), ..request.clone() }, Authority::Generation),
        (
            RegistrationRequest { operation_id: OperationId::parse(&"9".repeat(32)).unwrap(), ..request.clone() },
            Authority::Operation,
        ),
    ] {
        let Standing::Unauthorized { authority, .. } = standing(&mut fx, &invalid) else {
            panic!("{invalid:?}");
        };
        assert_eq!(authority, expected, "{invalid:?}");
    }
    assert_eq!(fx.phase(&request), Phase::Registering);
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    assert_eq!(
        standing(&mut fx, &request),
        Standing::Committed(committed_reply(1, 1)),
        "committed under its permit"
    );

    // A refused round: refused only by its recorded refusal, with its reason.
    let stale = facts(json!({ "relativePath": "elsewhere.zip" }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let refused = fx.round(2, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(stale))]);
    let Registered::Refused(why) = fx.store.register_generated(&refused, Phase::Cleanup).unwrap() else {
        panic!("a stale round is refused");
    };
    assert_eq!(standing(&mut fx, &refused), Standing::Refused(why));

    // A receipt under another permit, and a current round without a
    // receipt in `cleanup`, contradict the request.
    let other = round(&mut fx, 3);
    fx.conn()
        .execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, 1, ?2, '{}', 1)",
            [other.operation_id.as_str(), "f".repeat(32).as_str()],
        )
        .unwrap();
    assert!(matches!(standing(&mut fx, &other), Standing::Contradicted(_)));
    let cleaned = round(&mut fx, 4);
    fx.conn()
        .execute("UPDATE native_operations SET phase = 'cleanup' WHERE operation_id = ?1", [cleaned.operation_id.as_str()])
        .unwrap();
    assert!(matches!(standing(&mut fx, &cleaned), Standing::Contradicted(_)));

    let deletion = fx.round(5, "Delete category", ARCHIVES_V2(), &[(Effect::Publish, path, Some(context.clone()))]);
    assert!(matches!(standing(&mut fx, &deletion), Standing::Unauthorized { authority: Authority::Operation, .. }));
    assert_eq!(fx.receipts(), 2);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 1);
}

/// A round that the catalogue no longer matches, as `n`.
fn stale_round(fx: &mut Fixture, n: u8) -> RegistrationRequest {
    let stale = facts(json!({ "relativePath": "elsewhere.zip" }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    fx.round(n, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, "out/set.zip", Some(stale))])
}

/// A round the catalogue accepts, as `n`.
fn valid_round(fx: &mut Fixture, n: u8, path: &str) -> RegistrationRequest {
    let context = facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    fx.round(n, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Publish, path, Some(context))])
}

/// REG-02 atomicity: the refusal's record and the round's settlement to
/// `attention` commit in the refusing transaction together or not at all.
/// When either cannot be written, the whole transaction rolls back as a
/// database failure: the round stays `registering` under its permit with no
/// record, never `attention` without its refusal, and a later attempt then
/// refuses it with both.
#[test]
fn a_refusal_and_its_settlement_commit_together_or_not_at_all() {
    let mut fx = Fixture::new();
    let request = stale_round(&mut fx, 1);
    for trigger in [
        "CREATE TRIGGER fail_settlement BEFORE UPDATE OF phase ON native_operations
         WHEN NEW.phase = 'attention' BEGIN SELECT RAISE(ABORT, 'settlement failed'); END",
        "CREATE TRIGGER fail_record BEFORE INSERT ON native_registration_refusals
         BEGIN SELECT RAISE(ABORT, 'record failed'); END",
    ] {
        fx.conn().execute_batch(trigger).unwrap();
        let failed = fx.store.register_generated(&request, Phase::Cleanup);
        assert!(matches!(failed, Err(PersistenceError::Sqlite(_))), "{failed:?}");
        assert_eq!(fx.phase(&request), Phase::Registering);
        assert!(fx.refusals().is_empty());
        assert_eq!(fx.store.write(|w| w.registration_standing(&request)).unwrap(), Standing::Registering);
        fx.conn()
            .execute_batch("DROP TRIGGER IF EXISTS fail_settlement; DROP TRIGGER IF EXISTS fail_record")
            .unwrap();
    }
    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("the stale round is refused");
    };
    assert_eq!(fx.refusals(), [(1, request.permit_token.clone(), why)]);
    assert_eq!((fx.phase(&request), fx.receipts()), (Phase::Attention, 0));
}

/// REG-03: a round that historical registration left in `attention` (its
/// reported refusal, as the application reported every failure it did not
/// classify) has neither a receipt nor a recorded refusal: it is
/// unconfirmed, and the shared transaction never reports it refused. It may
/// be requested again automatically, under the same round and permit, and
/// then commits through the same transaction; a round being registered,
/// committed or a removal is not requested again.
#[test]
fn historical_attention_is_unconfirmed_and_may_be_requested_again() {
    let mut fx = Fixture::new();
    let request = valid_round(&mut fx, 1, "out/set.zip");
    let id = request.operation_id.clone();
    let reattempt = |fx: &mut Fixture, id: &OperationId| fx.store.write(|w| w.reattempt_standing(id)).unwrap();
    assert_eq!(reattempt(&mut fx, &id), Reattempt::Ineligible(Standing::Registering));
    assert!(fx.store.write(|w| w.reattempt_registration(&id)).is_err());

    // The historical report of a refusal records nothing.
    assert_eq!(
        fx.store.settle_registration(&id, request.round, Phase::Attention, true).unwrap(),
        RoundSettlement::Uncommitted
    );
    assert_eq!(fx.store.write(|w| w.registration_standing(&request)).unwrap(), Standing::Unconfirmed);
    let replayed = fx.store.register_generated(&request, Phase::Cleanup);
    assert!(matches!(replayed, Err(PersistenceError::Conflict(_))), "never a refusal: {replayed:?}");
    assert_eq!((fx.phase(&request), fx.receipts(), fx.refusals().len()), (Phase::Attention, 0, 0));

    assert_eq!(reattempt(&mut fx, &id), Reattempt::Eligible(request.clone()));
    assert_eq!(fx.store.write(|w| w.reattempt_registration(&id)).unwrap(), request);
    assert_eq!(fx.phase(&request), Phase::Registering);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert!(matches!(decided, Registered::Committed { replayed: false, .. }), "{decided:?}");
    assert!(matches!(reattempt(&mut fx, &id), Reattempt::Ineligible(Standing::Committed(_))));
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 1);

    // A removal round (only standalone captures) is closed and restored,
    // never requested again.
    let removal = fx.round(2, ARCHIVE_LABEL, ARCHIVES_V2(), &[(Effect::Capture, "out/old.zip", None)]);
    fx.conn()
        .execute("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1", [removal.operation_id.as_str()])
        .unwrap();
    assert!(matches!(
        reattempt(&mut fx, &removal.operation_id),
        Reattempt::Ineligible(Standing::Unauthorized { authority: Authority::Operation, .. })
    ));
    assert!(fx.store.write(|w| w.reattempt_registration(&removal.operation_id)).is_err());
    assert_eq!(fx.phase(&removal), Phase::Attention);
}

/// Contradictory refusal evidence is reported, never overwritten or acted
/// on: a round with both a receipt and a refusal, a refusal under a permit
/// that is not the operation's, and a refusal still recorded for a round
/// being registered. Nothing is registered, retried or removed.
#[test]
fn contradictory_refusal_evidence_is_never_overwritten() {
    let mut fx = Fixture::new();
    let record = |fx: &Fixture, request: &RegistrationRequest, permit: &str| {
        fx.conn()
            .execute(
                "INSERT INTO native_registration_refusals (operation_id, registration_round, permit_token, reason, refused_at)
                 VALUES (?1, ?2, ?3, 'recorded', 1)",
                rusqlite::params![request.operation_id.as_str(), request.round, permit],
            )
            .unwrap();
    };
    let standing = |fx: &mut Fixture, request: &RegistrationRequest| fx.store.write(|w| w.registration_standing(request)).unwrap();

    // Refused, then a receipt for the same round.
    let both = stale_round(&mut fx, 1);
    assert!(matches!(fx.store.register_generated(&both, Phase::Cleanup).unwrap(), Registered::Refused(_)));
    fx.conn()
        .execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, 1, ?2, '{}', 1)",
            [both.operation_id.as_str(), both.permit_token.as_str()],
        )
        .unwrap();
    assert!(matches!(standing(&mut fx, &both), Standing::Contradicted(_)));
    assert!(fx.store.register_generated(&both, Phase::Cleanup).is_err());
    assert!(fx.store.write(|w| w.retry_registration(&both.operation_id)).is_err());

    // In `attention`, refused under another permit.
    let foreign = valid_round(&mut fx, 2, "out/foreign.zip");
    fx.conn()
        .execute("UPDATE native_operations SET phase = 'attention' WHERE operation_id = ?1", [foreign.operation_id.as_str()])
        .unwrap();
    record(&fx, &foreign, &"f".repeat(32));
    assert!(matches!(standing(&mut fx, &foreign), Standing::Contradicted(_)));
    assert!(matches!(fx.store.write(|w| w.reattempt_standing(&foreign.operation_id)).unwrap(), Reattempt::Ineligible(Standing::Contradicted(_))));
    assert!(fx.store.write(|w| w.retry_registration(&foreign.operation_id)).is_err());
    assert!(fx.store.register_generated(&foreign, Phase::Cleanup).is_err());
    assert_eq!(fx.phase(&foreign), Phase::Attention);

    // Being registered while a refusal of its round is still recorded.
    let lingering = valid_round(&mut fx, 3, "out/lingering.zip");
    record(&fx, &lingering, &lingering.permit_token);
    assert!(matches!(standing(&mut fx, &lingering), Standing::Contradicted(_)));
    assert!(matches!(fx.store.register_generated(&lingering, Phase::Cleanup), Err(PersistenceError::Conflict(_))));
    assert_eq!(fx.phase(&lingering), Phase::Registering);

    assert_eq!(fx.refusals().len(), 3, "no evidence was removed");
    assert_eq!(fx.receipts(), 1);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 0, "nothing was registered");
}

// D2-REG01: the round's members are read one at a time; the decisions below
// are those the registration made when it held every member at once.

const UNREADABLE_COMIC: &str =
    "a historical Archive registration was refused: a comic source update requires a canonical comic path and captured source state";
const CONFLICTING_COMIC: &str =
    "a historical Archive registration was refused: a comic source update conflicts with its publication destination";

/// Owned items, as [`Fixture::round`] takes them borrowed.
type Items = Vec<(Effect, String, Option<Value>)>;

fn borrowed(items: &Items) -> Vec<(Effect, &str, Option<Value>)> {
    items.iter().map(|(effect, path, context)| (*effect, path.as_str(), context.clone())).collect()
}

/// A validation pass reads every member before any statement: a later
/// member's invalid context refuses the round, although an earlier member's
/// statement would have refused it differently, and nothing is written.
#[test]
fn a_later_invalid_member_refuses_before_any_earlier_statement() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute_batch(&format!(
            "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
                 VALUES (7, 'out/held.zip', 'zip', 'archives', '{f}', 1);
             INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (7, 'wm/held.png', 'held.png', 'png');",
            f = sha('f')
        ))
        .unwrap();
    let archive = |path: &str| facts(json!({ "relativePath": path }), Some(archive_authorization(Value::Null, None)), &sha('a'), 10);
    let mut invalid = archive("out/b.zip");
    invalid.as_object_mut().unwrap().remove("sha256");
    let request = fx.round(
        1,
        ARCHIVE_LABEL,
        ARCHIVES_V2(),
        &[
            (Effect::Publish, "out/held.zip", Some(archive("out/held.zip"))),
            (Effect::Publish, "out/a.zip", Some(archive("out/a.zip"))),
            (Effect::Publish, "out/b.zip", Some(invalid)),
        ],
    );
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    let why = "the registration round's item 2 is not a native Archive publication".to_owned();
    assert_eq!(decided, Registered::Refused(why.clone()));
    assert_eq!(fx.refusals(), [(request.round, request.permit_token.clone(), why)]);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 1);

    let plan = |path: &str, filename: Option<&str>| {
        let mut plan = json!({
            "relativePath": path, "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
            "extension": "png", "categoryId": 40, "nestedPath": "", "variant": "single",
        });
        if let Some(filename) = filename {
            plan["filename"] = json!(filename);
        }
        facts(plan, None, &sha('c'), 12)
    };
    let request = fx.round(
        2,
        WATERMARK_LABEL,
        json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" }),
        &[
            (Effect::Publish, "wm/held.png", Some(plan("wm/held.png", Some("held.png")))),
            (Effect::Publish, "wm/x.png", Some(plan("wm/x.png", Some("x.png")))),
            (Effect::Publish, "wm/y.png", Some(plan("wm/y.png", None))),
        ],
    );
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    assert_eq!(decided, Registered::Refused("the registration round's item 2 is not a native Watermark publication".to_owned()));
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE generated_by = 'watermark'"), 0);
    assert_eq!(fx.receipts(), 0);
}

/// A refusal by a later member's statement rolls back every earlier
/// member's row: nothing of the round is kept, and the refusal is recorded
/// with the round's settlement.
#[test]
fn a_later_refusal_rolls_back_every_earlier_members_row() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute("INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (7, 'wm/c_wm.png', 'c.png', 'png')", [])
        .unwrap();
    let output = |path: &str| {
        let plan = json!({ "relativePath": path, "filename": "f.png", "extension": "png" });
        facts(plan, Some(watermark_authorization(Value::Null)), &sha('e'), 11)
    };
    let context = json!({ "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" });
    let request = fx.round(
        1,
        WATERMARK_LABEL,
        context,
        &[
            (Effect::Publish, "wm/a_wm.png", Some(output("wm/a_wm.png"))),
            (Effect::Publish, "wm/b_wm.png", Some(output("wm/b_wm.png"))),
            (Effect::Publish, "wm/c_wm.png", Some(output("wm/c_wm.png"))),
        ],
    );
    let Registered::Refused(why) = fx.store.register_generated(&request, Phase::Cleanup).unwrap() else {
        panic!("the third output's destination is held")
    };
    assert!(why.contains("catalogue refused"), "{why}");
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE generated_by = 'watermark'"), 0);
    assert_eq!(fx.count("SELECT count(*) FROM native_registration_identities"), 0, "the earlier members' identities rolled back too");
    assert_eq!((fx.receipts(), fx.phase(&request)), (0, Phase::Attention));
    assert_eq!(fx.refusals(), [(request.round, request.permit_token.clone(), why)]);
}

/// REG-05: a committed round's receipt carries the versioned identity
/// marker, and its identities, full-width as the registration returned
/// them, are recorded with it and read back complete; a replay registers
/// nothing more and records no identity twice. A refused round records
/// none. A historical receipt without the marker has unknown identities,
/// never reconstructed, and records that contradict a receipt are a
/// consistency failure.
#[test]
fn registration_identities_are_recorded_with_their_receipt() {
    let mut fx = Fixture::new();
    let identities = |fx: &mut Fixture, request: &RegistrationRequest, after: Option<(u32, &str)>| {
        fx.store.write(|w| w.registration_identities(&request.operation_id, request.round, after, 8))
    };
    let artifact = |fx: &Fixture, path: &str| -> i64 {
        fx.conn()
            .query_row("SELECT id FROM generated_artifacts WHERE relative_path = ?1", [path], |row| row.get(0))
            .unwrap()
    };

    let first = valid_round(&mut fx, 1, "out/a.zip");
    let decided = fx.store.register_generated(&first, Phase::Cleanup).unwrap();
    assert_eq!(decided, Registered::Committed { reply: r#"{"registered":1,"identities":{"version":1,"count":1}}"#.to_owned(), replayed: false });
    let recorded = Identities::Recorded { count: 1, identities: vec![Identity { ordinal: 0, role: ARTIFACT, id: artifact(&fx, "out/a.zip") }] };
    assert_eq!(identities(&mut fx, &first, None).unwrap(), Some(recorded));
    assert_eq!(identities(&mut fx, &first, Some((0, ARTIFACT))).unwrap(), Some(Identities::Recorded { count: 1, identities: vec![] }));

    // The widest id the application issues is kept exactly.
    fx.conn().execute("UPDATE generated_artifacts SET id = 9007199254740990", []).unwrap();
    let widest = valid_round(&mut fx, 2, "out/b.zip");
    fx.store.register_generated(&widest, Phase::Cleanup).unwrap();
    assert_eq!(artifact(&fx, "out/b.zip"), 9_007_199_254_740_991);
    let recorded = Identities::Recorded { count: 1, identities: vec![Identity { ordinal: 0, role: ARTIFACT, id: 9_007_199_254_740_991 }] };
    assert_eq!(identities(&mut fx, &widest, None).unwrap(), Some(recorded.clone()));
    let replayed = fx.store.register_generated(&widest, Phase::Cleanup).unwrap();
    assert!(matches!(replayed, Registered::Committed { replayed: true, ref reply } if reply == &committed_reply(1, 1)), "{replayed:?}");
    assert_eq!(identities(&mut fx, &widest, None).unwrap(), Some(recorded));
    assert_eq!(fx.count("SELECT count(*) FROM native_registration_identities"), 2);

    let stale = stale_round(&mut fx, 3);
    assert!(matches!(fx.store.register_generated(&stale, Phase::Cleanup).unwrap(), Registered::Refused(_)));
    assert_eq!(identities(&mut fx, &stale, None).unwrap(), None, "no receipt");
    assert_eq!(fx.count("SELECT count(*) FROM native_registration_identities"), 2);

    // A historical receipt, written before the marker existed.
    let historical = valid_round(&mut fx, 4, "out/c.zip");
    fx.conn()
        .execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, '{\"registered\":1}', 0)",
            rusqlite::params![historical.operation_id.as_str(), historical.round, historical.permit_token],
        )
        .unwrap();
    assert_eq!(identities(&mut fx, &historical, None).unwrap(), Some(Identities::Unknown));
    let contradicted = |fx: &mut Fixture, request: &RegistrationRequest| {
        assert!(matches!(identities(fx, request, None), Err(PersistenceError::Conflict(_))));
    };
    fx.conn()
        .execute(
            "INSERT INTO native_registration_identities (operation_id, registration_round, ordinal, role, entity_id)
             VALUES (?1, ?2, 0, 'artifact', 5)",
            rusqlite::params![historical.operation_id.as_str(), historical.round],
        )
        .unwrap();
    contradicted(&mut fx, &historical);
    fx.conn()
        .execute("DELETE FROM native_registration_identities WHERE operation_id = ?1", [first.operation_id.as_str()])
        .unwrap();
    contradicted(&mut fx, &first);
}

/// Historical rounds apply their replacements before their insertions, each
/// in ordinal order, in separate readings of the members: a stale
/// replacement refuses the round before an earlier member's insertion could,
/// and committed insertions are numbered in ordinal order after every
/// replacement.
#[test]
fn historical_replacements_come_before_insertions() {
    let mut fx = Fixture::new();
    fx.conn()
        .execute_batch(&format!(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at,
                 category_id, nested_path, generated_by, generated_source_asset_id, generated_source_relative_path,
                 generated_mode, generated_variant, generated_output_sha256, generated_watermark_id, source_generation)
                 VALUES (602, 7, 'wm/r_wm.png', 'r_wm.png', 'png', 9, '2020-01-01T00:00:00.000Z', 40, '', 'watermark',
                         5, 'Final/a.png', 'custom', 'single', '{d}', 3, 2);
             INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (7, 'wm/held.png', 'held.png', 'png');
             INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes)
                 VALUES (101, 7, 'out/r.cbz', 'cbz', 'archives', 'standalone', '{a}', 1),
                        (102, 7, 'out/held.cbz', 'cbz', 'archives', 'standalone', '{a}', 1);",
            d = sha('d'),
            a = sha('a')
        ))
        .unwrap();
    let watermark_plan = |path: &str, generation: Option<i64>| {
        let mut plan = json!({
            "relativePath": path, "sourceAssetId": 5, "sourceRelativePath": "Final/a.png",
            "filename": "o.png", "extension": "png", "categoryId": 40, "nestedPath": "", "variant": "single",
        });
        if let Some(generation) = generation {
            plan["destination"] = json!({
                "id": 602, "generated_source_asset_id": 5, "generated_source_relative_path": "Final/a.png",
                "generated_mode": "custom", "generated_variant": "single", "generated_output_sha256": sha('d'),
                "generated_watermark_id": 3, "provenance": null, "extension": "png", "size_bytes": 9,
                "modified_at": "2020-01-01T00:00:00.000Z", "is_present": 1, "source_animated": null,
                "source_generation": generation,
            });
        }
        facts(plan, None, &sha('e'), 11)
    };
    let watermark = json!({ "operation": "watermark", "version": 1, "watermarkId": 3, "mode": "custom" });
    // The insertion at ordinal 0 would be refused by the catalogue; the stale
    // replacement at ordinal 2 is applied, and refused, first.
    let request = fx.round(
        1,
        WATERMARK_LABEL,
        watermark.clone(),
        &[
            (Effect::Publish, "wm/held.png", Some(watermark_plan("wm/held.png", None))),
            (Effect::Capture, "wm/r_wm.png", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "wm/r_wm.png", Some(watermark_plan("wm/r_wm.png", Some(1)))),
        ],
    );
    assert_eq!(
        fx.store.register_generated(&request, Phase::Cleanup).unwrap(),
        Registered::Refused(
            "a historical Watermark registration was refused: the Watermark replacement did not match the expected database state"
                .to_owned()
        )
    );
    let request = fx.round(
        2,
        WATERMARK_LABEL,
        watermark,
        &[
            (Effect::Publish, "wm/n1.png", Some(watermark_plan("wm/n1.png", None))),
            (Effect::Capture, "wm/r_wm.png", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "wm/r_wm.png", Some(watermark_plan("wm/r_wm.png", Some(2)))),
            (Effect::Publish, "wm/n2.png", Some(watermark_plan("wm/n2.png", None))),
        ],
    );
    assert_eq!(
        fx.store.register_generated(&request, Phase::Cleanup).unwrap(),
        Registered::Committed { reply: committed_reply(3, 3), replayed: false }
    );
    assert_eq!(fx.count("SELECT source_generation FROM assets WHERE id = 602"), 3);
    assert_eq!(
        fx.count("SELECT count(*) FROM assets a JOIN assets b ON a.relative_path = 'wm/n1.png' AND b.relative_path = 'wm/n2.png' WHERE a.id < b.id"),
        1
    );

    let archive_plan = |path: &str, artifact: Option<char>| {
        let mut plan = json!({ "relativePath": path, "kind": "cbz" });
        if let Some(digest) = artifact {
            plan["artifact"] = json!({ "id": 101, "sha256": sha(digest), "output_provenance": null });
        }
        facts(plan, None, &sha('b'), 20)
    };
    let archives = json!({ "operation": "archives", "version": 1 });
    let request = fx.round(
        3,
        ARCHIVE_LABEL,
        archives.clone(),
        &[
            (Effect::Publish, "out/held.cbz", Some(archive_plan("out/held.cbz", None))),
            (Effect::Capture, "out/r.cbz", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "out/r.cbz", Some(archive_plan("out/r.cbz", Some('c')))),
        ],
    );
    assert_eq!(
        fx.store.register_generated(&request, Phase::Cleanup).unwrap(),
        Registered::Refused(
            "a historical Archive registration was refused: the generated artifact replacement did not match the expected database state"
                .to_owned()
        )
    );
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts"), 2);
    let request = fx.round(
        4,
        ARCHIVE_LABEL,
        archives,
        &[
            (Effect::Publish, "out/n1.cbz", Some(archive_plan("out/n1.cbz", None))),
            (Effect::Capture, "out/r.cbz", Some(json!({ "superseded": "dispose_file" }))),
            (Effect::Replace, "out/r.cbz", Some(archive_plan("out/r.cbz", Some('a')))),
            (Effect::Publish, "out/n2.cbz", Some(archive_plan("out/n2.cbz", None))),
        ],
    );
    assert!(matches!(fx.store.register_generated(&request, Phase::Cleanup).unwrap(), Registered::Committed { .. }));
    assert_eq!(fx.count(format!("SELECT count(*) FROM generated_artifacts WHERE id = 101 AND sha256 = '{}'", sha('b'))), 1);
    assert_eq!(
        fx.count(
            "SELECT count(*) FROM generated_artifacts a JOIN generated_artifacts b
             ON a.relative_path = 'out/n1.cbz' AND b.relative_path = 'out/n2.cbz' WHERE 102 < a.id AND a.id < b.id"
        ),
        1
    );
}

/// The historical comic source updates' decision as the registration made it
/// when every plan was held at once (the implementation D2-REG01 replaced):
/// in ordinal order, the first update that cannot be read or conflicts.
fn whole_round_comic_decision(items: &[(Effect, &str, Option<Value>)]) -> Option<&'static str> {
    let plans: Vec<(String, i64, Option<Value>)> = items
        .iter()
        .enumerate()
        .filter(|(_, (effect, ..))| *effect != Effect::Capture)
        .map(|(ordinal, (effect, path, context))| {
            let member = Member {
                ordinal: ordinal as u32,
                effect: effect.as_str().to_owned(),
                path: (*path).to_owned(),
                context: context.as_ref().map(Value::to_string),
            };
            let facts = Facts::read(&member, false).expect("a valid publication");
            let comic = facts.historical_comic().cloned();
            (member.path, facts.size_bytes, comic)
        })
        .collect();
    let mut comics: Vec<(i64, &str)> = Vec::new();
    for (_, size, comic) in &plans {
        let Some(comic) = comic else { continue };
        let Some(update) = ComicUpdate::read(comic) else {
            return Some(UNREADABLE_COMIC);
        };
        let destinations: Vec<_> = plans.iter().filter(|(path, ..)| path == update.path).collect();
        let conflicting = destinations.len() != 1
            || destinations[0].1 != *size
            || comics.iter().any(|(asset, path)| *asset == update.asset_id || *path == update.path);
        if conflicting {
            return Some(CONFLICTING_COMIC);
        }
        comics.push((update.asset_id, update.path));
    }
    None
}

/// A deterministic generator for the fixtures below.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

fn comic_update(asset: i64, path: &str, extension: &str) -> Value {
    json!({
        "assetId": asset, "relativePath": path, "expectedExtension": extension,
        "expectedSourceGeneration": 4, "expectedSizeBytes": 1, "expectedModifiedAt": null,
        "expectedIsPresent": true, "expectedSourceAnimated": null,
    })
}

fn comic_item(effect: Effect, path: &str, comic: Option<Value>, size: u64) -> (Effect, String, Option<Value>) {
    let mut plan = json!({ "relativePath": path, "kind": "cbz" });
    if let Some(comic) = comic {
        plan["comicSourceUpdate"] = comic;
    }
    (effect, path.to_owned(), Some(facts(plan, None, &sha('b'), size)))
}

/// Registers a historical Archive round of `items` and checks its decision
/// against [`whole_round_comic_decision`]; returns that decision.
fn check_comic_round(fx: &mut Fixture, n: u8, items: &Items) -> Option<&'static str> {
    let items = borrowed(items);
    let expected = whole_round_comic_decision(&items);
    let request = fx.round(n, ARCHIVE_LABEL, json!({ "operation": "archives", "version": 1 }), &items);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    match expected {
        Some(why) => assert_eq!(decided, Registered::Refused(why.to_owned()), "round {n} of {} members", items.len()),
        None => assert!(
            !matches!(&decided, Registered::Refused(why) if why == UNREADABLE_COMIC || why == CONFLICTING_COMIC),
            "round {n} of {} members: {decided:?}",
            items.len()
        ),
    }
    expected
}

/// Historical Archive comic source updates compared in blocks decide every
/// round exactly as the whole-round comparison did: the crafted rounds put
/// the first unreadable or conflicting update before, after and across
/// block boundaries (by count and by path bytes); the generated rounds vary
/// sizes, densities and the kind and position of the first failure.
#[test]
fn historical_comic_updates_compared_in_blocks_decide_as_the_whole_round_did() {
    let mut fx = Fixture::new();
    let path = |i: usize, pad: usize| format!("out/{}{i}.cbz", "p".repeat(pad));
    let crafted = |count: usize, pad: usize, edit: &dyn Fn(usize, &mut Option<Value>, &mut u64)| -> Items {
        (0..count)
            .map(|i| {
                let mut comic = Some(comic_update(1000 + i as i64, &path(i, pad), "cbz"));
                let mut size = 20;
                edit(i, &mut comic, &mut size);
                comic_item(Effect::Publish, &path(i, pad), comic, size)
            })
            .collect()
    };
    let cases: Vec<(Items, Option<&str>)> = vec![
        // An asset named again in a later block.
        (crafted(300, 0, &|i, comic, _| if i == 290 { *comic = Some(comic_update(1003, &path(290, 0), "cbz")) }), Some(CONFLICTING_COMIC)),
        // ... after an unreadable update in the same later block.
        (
            crafted(300, 0, &|i, comic, _| match i {
                280 => *comic = Some(comic_update(1280, &path(280, 0), "zip")),
                290 => *comic = Some(comic_update(1003, &path(290, 0), "cbz")),
                _ => {}
            }),
            Some(UNREADABLE_COMIC),
        ),
        // A conflict in a later block before an unreadable update in it.
        (
            crafted(300, 0, &|i, comic, _| match i {
                270 => *comic = Some(comic_update(1001, &path(270, 0), "cbz")),
                280 => *comic = Some(comic_update(1280, &path(280, 0), "zip")),
                _ => {}
            }),
            Some(CONFLICTING_COMIC),
        ),
        // A path named again across blocks of long paths (blocks by bytes).
        (crafted(120, 1000, &|i, comic, _| if i == 100 { *comic = Some(comic_update(5000, &path(10, 1000), "cbz")) }), Some(CONFLICTING_COMIC)),
        // Another publication as the destination: of another size, of the
        // same size, and one that does not exist.
        (
            crafted(260, 0, &|i, comic, size| match i {
                257 => *comic = None,
                258 => {
                    *comic = Some(comic_update(1258, &path(257, 0), "cbz"));
                    *size = 21;
                }
                _ => {}
            }),
            Some(CONFLICTING_COMIC),
        ),
        (
            crafted(260, 0, &|i, comic, _| match i {
                257 => *comic = None,
                258 => *comic = Some(comic_update(1258, &path(257, 0), "cbz")),
                _ => {}
            }),
            None,
        ),
        (crafted(260, 0, &|i, comic, _| if i == 258 { *comic = Some(comic_update(1258, "out/missing.cbz", "cbz")) }), Some(CONFLICTING_COMIC)),
        // Exactly one block, and one more.
        (crafted(256, 0, &|_, _, _| {}), None),
        (crafted(257, 0, &|i, comic, _| if i == 256 { *comic = Some(comic_update(1000, &path(256, 0), "cbz")) }), Some(CONFLICTING_COMIC)),
    ];
    let mut n = 0u8;
    for (items, expected) in &cases {
        n += 1;
        let decided = check_comic_round(&mut fx, n, items);
        assert_eq!(decided, *expected, "crafted round {n}");
    }

    let mut random = Lcg(0x5eed_c2b);
    let mut decisions = [0usize; 3];
    for _ in 0..48 {
        n += 1;
        let count = [1, 3, 40, 255, 256, 257, 300, 513][random.below(8) as usize];
        let density = 1 + random.below(4);
        let anomalies = 1 + random.below(3) * count as u64 / 4;
        let pads: Vec<usize> = (0..count).map(|_| random.below(400) as usize).collect();
        let items: Items = (0..count)
            .flat_map(|i| {
                let own = path(i, pads[i]);
                let mut comic = None;
                let mut size = 20;
                if random.below(4) < density {
                    let mut asset = 1000 + i as i64;
                    let mut target = own.clone();
                    let mut extension = "cbz";
                    if random.below(count as u64 * 2) < anomalies {
                        match random.below(5) {
                            0 => asset = 1000 + random.below(count as u64) as i64,
                            1 => {
                                let other = random.below(count as u64) as usize;
                                target = path(other, pads[other]);
                            }
                            2 => target = "out/missing.cbz".to_owned(),
                            3 => extension = "zip",
                            _ => size = 21,
                        }
                    }
                    comic = Some(comic_update(asset, &target, extension));
                }
                let mut items = Vec::new();
                if random.below(5) == 0 {
                    items.push((Effect::Capture, own.clone(), Some(json!({ "superseded": "dispose_file" }))));
                    items.push(comic_item(Effect::Replace, &own, comic, size));
                    // A replacement records its artifact.
                    let plan = &mut items[1].2.as_mut().unwrap()["plan"];
                    plan["artifact"] = json!({ "id": 1, "sha256": sha('a'), "output_provenance": null });
                } else {
                    items.push(comic_item(Effect::Publish, &own, comic, size));
                }
                items
            })
            .collect();
        let decided = check_comic_round(&mut fx, n, &items);
        decisions[match decided {
            None => 0,
            Some(UNREADABLE_COMIC) => 1,
            Some(_) => 2,
        }] += 1;
    }
    println!("generated rounds: {} decided by the statements, {} unreadable, {} conflicting", decisions[0], decisions[1], decisions[2]);
    assert!(decisions.iter().all(|count| *count > 0), "every decision is exercised: {decisions:?}");
}

/// A historical Archive round of many comic updates in several blocks
/// commits every update and every artifact, each update applied once.
#[test]
fn a_historical_round_of_many_comic_updates_commits_them_all() {
    let mut fx = Fixture::new();
    let conn = fx.conn();
    for i in 0..300i64 {
        conn.execute(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, source_generation)
             VALUES (?1, 7, ?2, 'c.cbz', 'cbz', 1, NULL, 4)",
            params![1000 + i, format!("out/c{i}.cbz")],
        )
        .unwrap();
    }
    drop(conn);
    let items: Items = (0..300)
        .map(|i| {
            let path = format!("out/c{i}.cbz");
            comic_item(Effect::Publish, &path, Some(comic_update(1000 + i as i64, &path, "cbz")), 20)
        })
        .collect();
    assert_eq!(check_comic_round(&mut fx, 1, &items), None);
    assert_eq!(fx.count("SELECT count(*) FROM generated_artifacts WHERE size_bytes = 20"), 300);
    assert_eq!(fx.count("SELECT count(*) FROM assets WHERE id >= 1000 AND source_generation = 5 AND size_bytes = 20"), 300);
    assert_eq!(fx.receipts(), 1);
}

/// What `shape` keeps of a parsed tree, as `json::Node::pruned` keeps it of
/// the text: the named members of an object, a container leaf empty.
fn projected(value: &Value, shape: &Shape) -> Value {
    match (shape, value) {
        (Shape::Object(fields), Value::Object(object)) => Value::Object(
            fields
                .iter()
                .filter_map(|(name, shape)| object.get(*name).map(|value| ((*name).to_owned(), projected(value, shape))))
                .collect(),
        ),
        (_, Value::Object(_)) => Value::Object(Map::new()),
        (_, Value::Array(_)) => Value::Array(Vec::new()),
        (_, leaf) => leaf.clone(),
    }
}

/// A context decoded from its spans reads every member the registration
/// reads exactly as the parsed context did: duplicate keys (the last
/// counts), escaped keys and strings, containers where a leaf is read,
/// leaves where an object is read, unknown members, and texts a parse
/// refuses or that are not objects.
#[test]
fn a_context_decoded_from_its_spans_reads_as_the_parsed_context() {
    let texts = [
        r#"{"plan":{"relativePath":"a","relativePath":"b","kind":"cbz"},"sha256":1,"sha256":"x"}"#,
        r#"{"plan":{"comicSourceUpdate":{"assetId":7,"relativePath":"o\/c.cbz","x":[1,{"y":2}]}},"other":{"plan":3}}"#,
        r#"{"plan":{"artifact":[1,2],"destination":"row","comicSourceUpdate":{"assetId":{"n":1}}},"modified":[1]}"#,
        r#"{"plan":"text","authorization":{"archive":{"kind":"zip","artifact":null},"archive":{"kind":"cbz"}}}"#,
        r#" { "size_bytes" : 12 , "modified" : { "seconds" : 1e3 , "nanoseconds" : -0 } , "provenance" : "v1:1:2:3" } "#,
        r#"{"plan":{"filename":"\"\\\né😀"},"plan":{"filename":"last"}}"#,
        r#"[1,2]"#,
        r#""text""#,
        r#"{"plan":}"#,
        r#"{"plan":{"variant":18446744073709551616}}"#,
        r#"{} trailing"#,
    ];
    for text in texts {
        let parsed = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(object)) => Some(Value::Object(object)),
            _ => None,
        };
        let expected = parsed.map(|value| projected(&value, &CONTEXT_SHAPE));
        assert_eq!(decoded(text, &CONTEXT_SHAPE).map(Value::Object), expected, "{text}");
    }
}

/// What registering `request` held at once on this thread, by the
/// allocation model of `crate::specification` (`crate::allocations`).
fn registration_peak(fx: &mut Fixture, request: &RegistrationRequest) -> (Registered, u64) {
    let (decided, peak) = crate::allocations::measure_charged(|| fx.store.register_generated(request, Phase::Cleanup));
    (decided.unwrap(), peak)
}

/// D2-REG01: what a registration holds at once does not grow with its
/// round's members, and stays within its accounted working storage
/// (`WORKING_BYTES`), for current Watermark rounds of contexts at their
/// columns' limits, decoded from escaped text, and for historical Archive
/// rounds whose comic updates of long paths are compared in many blocks.
#[test]
fn a_registration_holds_the_same_whatever_its_members() {
    let mut fx = Fixture::new();
    // An operation context at its column's limit, most of it escaped text
    // the registration does not read.
    let mut operation = json!({ "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom", "pad": "" });
    let fill = 65_536 - operation.to_string().len();
    operation["pad"] = json!("\n".repeat(fill / 2));
    assert!(operation.to_string().len() > 65_000 && operation.to_string().len() <= 65_536);
    let output = |n: usize, i: usize| {
        let path = format!("wm/{n}_{i}.png");
        let plan = json!({ "relativePath": path, "filename": "\"".repeat(3_000), "extension": "png", "unread": "\\".repeat(1_000) });
        let mut context = facts(plan, Some(watermark_authorization(Value::Null)), &sha('e'), 11);
        context["pad"] = json!("x".repeat(16_384 - context.to_string().len() - 10));
        assert!(context.to_string().len() > 16_000 && context.to_string().len() <= 16_384);
        (Effect::Publish, path, Some(context))
    };
    let mut peaks = Vec::new();
    for (n, members) in [(1u8, 2usize), (2, 48)] {
        let items: Items = (0..members).map(|i| output(n as usize, i)).collect();
        let request = fx.round(n, WATERMARK_LABEL, operation.clone(), &borrowed(&items));
        let (decided, peak) = registration_peak(&mut fx, &request);
        assert_eq!(decided, Registered::Committed { reply: committed_reply(members, members as i64), replayed: false });
        println!("current Watermark round of {members} members at the context limits: {peak} bytes held at most");
        peaks.push(peak);
    }

    // Historical comic updates of paths of 7 200 bytes: nine to a block, so
    // both rounds fill their blocks.
    let long = |i: usize| format!("out/{}{i}.cbz", "\u{1d4b3}".repeat(1_800));
    for (n, members) in [(3u8, 20usize), (4, 60)] {
        let items: Items = (0..members)
            .map(|i| comic_item(Effect::Publish, &long(i), Some(comic_update(1000 + i as i64, &long(i), "cbz")), 20))
            .collect();
        let request = fx.round(n, ARCHIVE_LABEL, json!({ "operation": "archives", "version": 1 }), &borrowed(&items));
        let (decided, peak) = registration_peak(&mut fx, &request);
        // No asset is indexed at the comic paths: the first update's
        // statement refuses the round once every update was compared.
        assert_eq!(
            decided,
            Registered::Refused(
                "a historical Archive registration was refused: the comic source update did not match the expected database state"
                    .to_owned()
            )
        );
        println!("historical Archive round of {members} comic updates of long paths: {peak} bytes held at most");
        peaks.push(peak);
    }
    println!("accounted working storage: {WORKING_BYTES} bytes");
    for peak in &peaks {
        assert!(*peak <= WORKING_BYTES, "{peak} > {WORKING_BYTES}");
    }
    // Neither grows with the members (a few allocations' slack); a round of
    // fewer comic updates than a block holds holds less.
    assert!(peaks[1] <= peaks[0] + 2_048, "{peaks:?}");
    assert!(peaks[3] <= peaks[2] + 2_048, "{peaks:?}");
}

/// Items whose contexts are given as their text.
type RawItems = Vec<(Effect, String, Option<String>)>;

fn raw(items: &Items) -> RawItems {
    items.iter().map(|(effect, path, context)| (*effect, path.clone(), context.as_ref().map(Value::to_string))).collect()
}

/// Registers a historical Archive round of `items`, of which only those
/// `member` names are its members, and checks its decision against
/// [`whole_round_comic_decision`] of the members, each context as a parse
/// of its text reads it; returns that decision.
fn check_raw_comic_round(fx: &mut Fixture, n: u8, items: &RawItems, member: impl Fn(usize) -> bool) -> Option<&'static str> {
    let members: Vec<(Effect, &str, Option<Value>)> = items
        .iter()
        .enumerate()
        .filter(|(ordinal, _)| member(*ordinal))
        .map(|(_, (effect, path, context))| (*effect, path.as_str(), context.as_deref().map(|text| serde_json::from_str(text).unwrap())))
        .collect();
    let expected = whole_round_comic_decision(&members);
    let items: Vec<(Effect, &str, Option<String>)> =
        items.iter().map(|(effect, path, context)| (*effect, path.as_str(), context.clone())).collect();
    let request = fx.round_of(n, ARCHIVE_LABEL, json!({ "operation": "archives", "version": 1 }), &items, member);
    let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
    match expected {
        Some(why) => assert_eq!(decided, Registered::Refused(why.to_owned()), "round {n} of {} items", items.len()),
        None => assert!(
            !matches!(&decided, Registered::Refused(why) if why == UNREADABLE_COMIC || why == CONFLICTING_COMIC),
            "round {n} of {} items: {decided:?}",
            items.len()
        ),
    }
    expected
}

/// C2B-C1: a block's destinations are resolved, and the block compared with
/// every earlier block, in one reading of the round after the block is read;
/// the round is decided exactly as the whole-round comparison decided it.
/// The cases put what that reading finds against what stopped the block:
/// destinations resolved together, a second destination later in the
/// reading (inside and after the block), a missing, differently sized or
/// differently cased destination, a destination or an earlier update only
/// among items outside the round, a kept update's conflict before a later
/// unreadable or conflicting update of its block, sparse member ordinals,
/// and an earlier update whose context escapes its key and repeats members
/// (the last counts).
#[test]
fn a_block_resolves_its_destinations_and_earlier_updates_as_the_whole_round_did() {
    let mut fx = Fixture::new();
    let path = |i: usize| format!("out/c{i}.cbz");
    let comics = |count: usize| -> Items {
        (0..count).map(|i| comic_item(Effect::Publish, &path(i), Some(comic_update(1000 + i as i64, &path(i), "cbz")), 20)).collect()
    };
    let with = |count: usize, edit: &dyn Fn(&mut Items)| -> RawItems {
        let mut items = comics(count);
        edit(&mut items);
        raw(&items)
    };
    let all = |_: usize| true;
    let retarget = |items: &mut Items, i: usize, asset: i64, target: &str, extension: &str| {
        items[i].2.as_mut().unwrap()["plan"]["comicSourceUpdate"] = comic_update(asset, target, extension);
    };
    let plain = |target: &str, size: u64| comic_item(Effect::Publish, target, None, size);
    let cases: Vec<(RawItems, Box<dyn Fn(usize) -> bool>, Option<&str>)> = vec![
        // Every destination of three blocks resolved, then one of the first
        // block's published again after every block, and inside its block.
        (with(600, &|_| {}), Box::new(all), None),
        (with(600, &|items| items.push(plain(&path(5), 20))), Box::new(all), Some(CONFLICTING_COMIC)),
        (with(300, &|items| items.insert(10, plain(&path(5), 20))), Box::new(all), Some(CONFLICTING_COMIC)),
        // Another publication of the same size as a destination, before the
        // update's block; of another size; of another case; nowhere.
        (with(300, &|items| { items.insert(1, plain("out/elsewhere.cbz", 20)); retarget(items, 271, 1270, "out/elsewhere.cbz", "cbz") }), Box::new(all), None),
        (with(300, &|items| { items.insert(1, plain("out/elsewhere.cbz", 21)); retarget(items, 271, 1270, "out/elsewhere.cbz", "cbz") }), Box::new(all), Some(CONFLICTING_COMIC)),
        (with(300, &|items| { items.insert(1, plain("out/Elsewhere.cbz", 20)); retarget(items, 271, 1270, "out/elsewhere.cbz", "cbz") }), Box::new(all), Some(CONFLICTING_COMIC)),
        // The only destination is an item outside the round.
        (with(300, &|items| { items.insert(1, plain("out/elsewhere.cbz", 20)); retarget(items, 271, 1270, "out/elsewhere.cbz", "cbz") }), Box::new(|ordinal| ordinal != 1), Some(CONFLICTING_COMIC)),
        // An update outside the round names a later block's asset and path.
        (with(300, &|items| { items.insert(3, comic_item(Effect::Publish, "out/x.cbz", Some(comic_update(1280, &path(279), "cbz")), 20)) }), Box::new(|ordinal| ordinal != 3), None),
        // A kept update's missing destination before an unreadable update
        // and before an update of the block's earlier asset: the kept
        // update's conflict decides.
        (with(300, &|items| { retarget(items, 258, 1258, "out/missing.cbz", "cbz"); retarget(items, 280, 1280, &path(280), "zip") }), Box::new(all), Some(CONFLICTING_COMIC)),
        (with(300, &|items| { retarget(items, 258, 1258, "out/missing.cbz", "cbz"); retarget(items, 280, 1259, &path(280), "cbz") }), Box::new(all), Some(CONFLICTING_COMIC)),
        // An unreadable update before a kept update's missing destination:
        // the block stops there, and nothing later is kept.
        (with(300, &|items| { retarget(items, 258, 1258, &path(258), "zip"); retarget(items, 280, 1280, "out/missing.cbz", "cbz") }), Box::new(all), Some(UNREADABLE_COMIC)),
        // An earlier block's asset named again after the block's own
        // conflict is found.
        (with(300, &|items| { retarget(items, 260, 1010, &path(260), "cbz"); retarget(items, 270, 1265, &path(270), "cbz") }), Box::new(all), Some(CONFLICTING_COMIC)),
    ];
    let mut n = 0u8;
    for (items, member, expected) in &cases {
        n += 1;
        assert_eq!(check_raw_comic_round(&mut fx, n, items, member), *expected, "round {n}");
    }

    // Sparse member ordinals: captured incumbents and items outside the
    // round between the members; one update names an earlier block's path.
    for conflict in [false, true] {
        let mut items = Items::new();
        for i in 0..400usize {
            let own = path(i);
            let asset = 1000 + i as i64;
            // 392 is in the second block; 32 is a comic publication of the first.
            let target = if conflict && i == 392 { path(32) } else { own.clone() };
            match i % 5 {
                0 => items.push((Effect::Publish, format!("out/outside{i}.cbz"), Some(facts(json!({ "relativePath": format!("out/outside{i}.cbz"), "kind": "cbz" }), None, &sha('b'), 20)))),
                1 => {
                    items.push((Effect::Capture, own.clone(), Some(json!({ "superseded": "dispose_file" }))));
                    items.push(comic_item(Effect::Replace, &own, Some(comic_update(asset, &target, "cbz")), 20));
                    items.last_mut().unwrap().2.as_mut().unwrap()["plan"]["artifact"] = json!({ "id": 1, "sha256": sha('a'), "output_provenance": null });
                }
                _ => items.push(comic_item(Effect::Publish, &own, Some(comic_update(asset, &target, "cbz")), 20)),
            }
        }
        let outside: Vec<bool> = items.iter().map(|(_, path, _)| path.starts_with("out/outside")).collect();
        n += 1;
        let decided = check_raw_comic_round(&mut fx, n, &raw(&items), |ordinal| !outside[ordinal]);
        assert_eq!(decided, conflict.then_some(CONFLICTING_COMIC), "sparse round {n}");
    }

    // An earlier update's context escapes the update's key and repeats its
    // asset and path, a decoy first: the last members count, as a parse of
    // the text reads them.
    for (asset, expected) in [(999_999, None), (1007, Some(CONFLICTING_COMIC))] {
        let mut items = raw(&comics(300));
        let text = items[7].2.take().unwrap();
        let escaped = text.replacen(
            r#""comicSourceUpdate":{"#,
            r#""comicSourceUpdate":{"relativePath":"out\/decoy.cbz","assetId":999999,"#,
            1,
        );
        assert_ne!(escaped, text);
        items[7].2 = Some(escaped);
        let mut retargeted = comics(300);
        retarget(&mut retargeted, 270, asset, &path(270), "cbz");
        items[270] = raw(&retargeted).swap_remove(270);
        n += 1;
        assert_eq!(check_raw_comic_round(&mut fx, n, &items, all), expected, "escaped round {n}");
    }
}

/// C2B-R1-B1: comparing a historical round's comic source updates reads the
/// round's members twice for each block, whatever the number of updates the
/// block holds; no update's destination is searched for in a reading of its
/// own, and no comparison decodes a context whole. Counted from the
/// registration itself (`observed`), with SQLite's own count of the virtual
/// machine steps its readings took.
#[test]
fn historical_comic_comparison_reads_the_round_twice_per_block_whatever_its_updates() {
    let mut fx = Fixture::new();
    let keys = COMIC_BLOCK_KEYS as u64;
    let mut registered = |n: u8, members: usize, comics: usize| -> observed::Observed {
        let path = |i: usize| format!("out/{n}/c{i}.cbz");
        let asset = |i: usize| i64::from(n) * 10_000 + i as i64;
        let conn = fx.conn();
        for i in 0..comics {
            conn.execute(
                "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, source_generation)
                 VALUES (?1, 7, ?2, 'c.cbz', 'cbz', 1, NULL, 4)",
                params![asset(i), path(i)],
            )
            .unwrap();
        }
        drop(conn);
        let items: Items = (0..members)
            .map(|i| comic_item(Effect::Publish, &path(i), (i < comics).then(|| comic_update(asset(i), &path(i), "cbz")), 20))
            .collect();
        let request = fx.round(n, ARCHIVE_LABEL, json!({ "operation": "archives", "version": 1 }), &borrowed(&items));
        observed::take();
        let decided = fx.store.register_generated(&request, Phase::Cleanup).unwrap();
        let observed = observed::take();
        assert_eq!(decided, Registered::Committed { reply: committed_reply(members, (members + comics) as i64), replayed: false });
        println!("{members} publications, {comics} comic updates: {observed:?}");
        observed
    };

    // Three blocks of a round of 600 publications, each a comic update.
    let (p, c) = (600u64, 600u64);
    let blocks = c.div_ceil(keys);
    assert_eq!(blocks, 3);
    let three = registered(1, p as usize, c as usize);
    assert_eq!(three.blocks, blocks, "blocks read");
    // One reading of the round compares each block.
    assert_eq!((three.comparisons.statements, three.comparisons.rows), (blocks, blocks * p));
    // The readings one at a time: counting, validation, one per block,
    // the comic updates' statements and the replacements' and insertions'.
    // The blocks read every member once, and each later block's first
    // update again.
    assert_eq!(three.members.statements, 5 + blocks);
    assert_eq!(three.members.rows, 5 * p + (p + blocks - 1));
    // Contexts decoded whole: validation, and the statements of the comic
    // updates, replacements and insertions; none to compare them.
    assert_eq!(three.whole, 4 * p);
    assert_eq!(three.comics, p + blocks - 1);
    assert_eq!(three.destinations, c);
    // Each later block reads the earlier blocks' members: 256, then 512.
    assert_eq!(three.earlier, (1..blocks).map(|block| block * keys).sum::<u64>());
    // A search of each update's destination in a reading of its own visits
    // at least every member for each update: more SQLite steps than every
    // reading here took together.
    let steps = three.members.steps + three.comparisons.steps;
    assert!(steps < c * p, "{steps} steps of the readings, not below {} of one visit per update and member", c * p);
    println!("600 updates in 3 blocks: {steps} SQLite steps in every reading ({} comparing), {} member visits by searches per update", three.comparisons.steps, c * p);

    // Rounds of as many members and one block: 200 or 256 comic updates
    // cost the same readings, row for row and step for step.
    let fewer = registered(2, p as usize, 200);
    let more = registered(3, p as usize, 256);
    assert_eq!((fewer.blocks, more.blocks), (1, 1));
    assert_eq!(
        (fewer.members, fewer.comparisons, fewer.whole, fewer.comics, fewer.earlier),
        (more.members, more.comparisons, more.whole, more.comics, more.earlier)
    );
    assert_eq!((fewer.destinations, more.destinations), (200, 256));
}

/// A block at its limits, its updates kept out of order, holds what its
/// accounting counts ([`COMIC_BLOCK_BYTES`]), by the allocation model of
/// `crate::specification` (`crate::allocations`), and finds every kept
/// asset and path, and nothing else.
#[test]
fn a_full_comic_block_holds_what_its_accounting_counts() {
    let paths: Vec<String> = (0..COMIC_BLOCK_KEYS).map(|i| format!("{i:0>256}")).collect();
    assert_eq!(paths.iter().map(String::len).sum::<usize>(), COMIC_BLOCK_PATH_BYTES);
    let order: Vec<usize> = (0..COMIC_BLOCK_KEYS).map(|i| i * 97 % COMIC_BLOCK_KEYS).collect();
    let (mut block, peak) = crate::allocations::measure_charged(|| {
        let mut block = ComicBlock::new();
        for &i in &order {
            assert!(!block.is_full_for(&paths[i]));
            assert!(block.keep(10_000 - i as i64, &paths[i], 20));
        }
        block
    });
    println!("a full block: {peak} bytes held at most, {COMIC_BLOCK_BYTES} accounted");
    assert!(peak <= COMIC_BLOCK_BYTES, "{peak} > {COMIC_BLOCK_BYTES}");
    assert!(peak + 1_024 >= COMIC_BLOCK_BYTES, "the bound is not loose: {peak}");
    assert!(block.is_full_for("x"));
    for (i, path) in paths.iter().enumerate() {
        assert!(block.holds(10_000 - i as i64, "none") && block.holds(1, path));
        assert!(!block.keep(10_000 - i as i64, "other", 20) && !block.keep(1, path, 20));
        assert_eq!(block.target_mut(path).map(|target| target.asset_id), Some(10_000 - i as i64));
    }
    assert!(!block.holds(10_000 - COMIC_BLOCK_KEYS as i64, &format!("{:0>255}", 0)));
    assert!(block.target_mut(&paths[0].to_uppercase().replace('0', "O")).is_none());
}
