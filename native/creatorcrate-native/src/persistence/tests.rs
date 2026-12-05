use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::records::*;
use super::*;
use crate::filesystem::workspace::tests::Scratch;

pub(crate) const GENERATION: &str = "0123456789abcdef0123456789abcdef";
/// The WAL-reset corruption bug is fixed in SQLite 3.51.3 and later
/// (https://sqlite.org/wal.html, "The WAL-Reset Bug").
const WAL_RESET_FIX: i32 = 3_051_003;

/// A disposable database shaped like the application's: WAL mode and the
/// `app_meta` table of migration 001 holding a database generation.
pub(crate) fn database(scratch: &Scratch, name: &str, schema: Option<&str>) -> PathBuf {
    let path = scratch.path.join(name);
    let conn = Connection::open(&path).unwrap();
    let _: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .unwrap();
    conn.execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
        .unwrap();
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
        [GENERATION_KEY, GENERATION],
    )
    .unwrap();
    if let Some(sql) = schema {
        conn.execute_batch(sql).unwrap();
    }
    path
}

fn id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

fn operation(n: u8) -> NewOperation {
    NewOperation {
        id: id(n),
        label: "Archive".to_owned(),
        project_id: Some(7),
        root_label: "projects".to_owned(),
        private_dir: format!("op-{n:032x}"),
        registration_context: None,
    }
}

fn item(ordinal: u32, effect: Effect, path: &str, source: Option<&str>) -> NewItem {
    NewItem {
        ordinal,
        effect,
        path: path.to_owned(),
        source_path: source.map(str::to_owned),
        registration_context: None,
    }
}

fn pragma(store: &Store, name: &str) -> String {
    store
        .conn
        .pragma_query_value(None, name, |row| row.get::<_, rusqlite::types::Value>(0))
        .map(|value| match value {
            rusqlite::types::Value::Integer(n) => n.to_string(),
            rusqlite::types::Value::Text(t) => t,
            other => format!("{other:?}"),
        })
        .unwrap()
}

#[test]
fn configures_the_connection_and_round_trips_records() {
    assert!(
        rusqlite::version_number() >= WAL_RESET_FIX,
        "bundled SQLite {} predates the WAL-reset fix",
        rusqlite::version()
    );
    eprintln!("bundled SQLite {}", rusqlite::version());

    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.generation(), GENERATION);
    assert_eq!(pragma(&store, "journal_mode"), "wal");
    assert_eq!(pragma(&store, "foreign_keys"), "1");
    assert_eq!(pragma(&store, "synchronous"), "2");
    assert_eq!(pragma(&store, "busy_timeout"), "5000");

    let op = id(1);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            w.insert_item(&op, &item(0, Effect::Publish, "Final/a.cbz", None))?;
            w.insert_item(
                &op,
                &item(1, Effect::Replace, "Final/b.png", Some("WIP/b.png")),
            )
        })
        .unwrap();
    let preparing = store.operation(&op).unwrap().unwrap();
    assert_eq!(preparing.phase, Phase::Preparing);
    assert_eq!(preparing.generation, GENERATION);
    assert_eq!(preparing.registration_round, 0);
    assert_eq!(preparing.permit_token, None);

    store
        .write(|w| {
            w.advance(&op, Phase::Preparing, Phase::Executing)?;
            w.record_item(
                &op,
                0,
                &ItemOutcome {
                    state: ItemState::Applied,
                    stage_name: Some("stage-0".to_owned()),
                    stage_length: Some(4096),
                    retained_slot: None,
                    retained_kind: None,
                    pending: true,
                    detail: None,
                },
            )?;
            w.record_item(
                &op,
                1,
                &ItemOutcome {
                    state: ItemState::Uncertain,
                    stage_name: None,
                    stage_length: None,
                    retained_slot: Some("slot-1".to_owned()),
                    retained_kind: Some(RetainedKind::File),
                    pending: true,
                    detail: Some("EEXIST after link".to_owned()),
                },
            )
        })
        .unwrap();
    let items = store.items(&op).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        (items[0].state, items[0].stage_length),
        (ItemState::Applied, Some(4096))
    );
    assert_eq!(items[1].effect, Effect::Replace);
    assert_eq!(items[1].source_path.as_deref(), Some("WIP/b.png"));
    assert_eq!(items[1].state, ItemState::Uncertain);
    assert_eq!(items[1].retained_kind, Some(RetainedKind::File));
    assert_eq!(items[1].detail.as_deref(), Some("EEXIST after link"));
    assert!(
        items
            .iter()
            .all(|i| i.pending && i.registered_round.is_none())
    );

    // A wrong expected phase is refused and rolls back the whole transaction.
    let refused = store.write(|w| {
        w.record_item(
            &op,
            0,
            &ItemOutcome {
                state: ItemState::NotApplied,
                stage_name: None,
                stage_length: None,
                retained_slot: None,
                retained_kind: None,
                pending: false,
                detail: None,
            },
        )?;
        w.advance(&op, Phase::Preparing, Phase::Cleanup)
    });
    assert!(matches!(refused, Err(PersistenceError::Conflict(_))));
    assert_eq!(store.items(&op).unwrap()[0].state, ItemState::Applied);

    // Receipts as the Node.js registration transaction would write them: one
    // per round, a duplicate refused, and still readable once settled.
    let receipt = "INSERT INTO native_registration_receipts
        (operation_id, registration_round, permit_token, reply, committed_at)
        VALUES (?1, 1, ?2, '{}', 1)";
    store
        .conn
        .execute(receipt, [op.as_str(), GENERATION])
        .unwrap();
    assert!(
        store
            .conn
            .execute(receipt, [op.as_str(), GENERATION])
            .is_err()
    );
    store
        .write(|w| w.settle(&op, Phase::Executing, "completed"))
        .unwrap();
    let settled = store.operation(&op).unwrap().unwrap();
    assert_eq!(
        (settled.phase, settled.outcome.as_deref()),
        (Phase::Settled, Some("completed"))
    );
    let receipts: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM native_registration_receipts WHERE operation_id = ?1",
            [op.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receipts, 1);

    // Constraints of the exact SQL: a registering phase needs a permit, and an
    // item cannot name a missing operation.
    assert!(matches!(
        store.write(|w| {
            w.insert_operation(&operation(2))?;
            w.advance(&id(2), Phase::Preparing, Phase::Registering)
        }),
        Err(PersistenceError::Sqlite(_))
    ));
    assert!(store.operation(&id(2)).unwrap().is_none());
    assert!(matches!(
        store.write(|w| w.insert_item(&id(3), &item(0, Effect::Remove, "x", None))),
        Err(PersistenceError::Sqlite(_))
    ));

    store.close().unwrap();
}

#[test]
fn refuses_unusable_databases_without_creating_anything() {
    let scratch = Scratch::new();
    let open = |path: &Path| Store::open(path).err().expect("open must be refused");

    let missing = scratch.path.join("missing.db");
    assert!(matches!(open(&missing), PersistenceError::Sqlite(_)));
    assert!(!missing.exists());

    let bare = database(&scratch, "bare.db", None);
    assert!(matches!(open(&bare), PersistenceError::SchemaMissing));
    let tables: i64 = Connection::open(&bare)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'native_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0, "a refused open must not create tables");

    let altered = schema::EFFECTS_SQL.replace("<= 1024", "<= 2048");
    assert_ne!(altered, schema::EFFECTS_SQL);
    let altered = database(&scratch, "altered.db", Some(&altered));
    assert!(matches!(
        open(&altered),
        PersistenceError::SchemaIncompatible(_)
    ));

    let extra = database(&scratch, "extra.db", Some(schema::EFFECTS_SQL));
    Connection::open(&extra)
        .unwrap()
        .execute_batch("CREATE INDEX extra ON native_operations (label);")
        .unwrap();
    assert!(matches!(
        open(&extra),
        PersistenceError::SchemaIncompatible(_)
    ));

    let rollback = database(&scratch, "rollback.db", Some(schema::EFFECTS_SQL));
    Connection::open(&rollback)
        .unwrap()
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();
    assert!(matches!(
        open(&rollback),
        PersistenceError::Configuration(_)
    ));
    let journal: String = Connection::open(&rollback)
        .unwrap()
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(
        journal, "delete",
        "a refused open must not change the journal mode"
    );

    let ungenerated = database(&scratch, "ungenerated.db", Some(schema::EFFECTS_SQL));
    Connection::open(&ungenerated)
        .unwrap()
        .execute("DELETE FROM app_meta", [])
        .unwrap();
    assert!(matches!(
        open(&ungenerated),
        PersistenceError::GenerationInvalid
    ));
}

#[test]
fn refuses_writes_after_the_generation_rotates() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    assert!(matches!(
        Store::open_expecting(&path, "fedcba9876543210fedcba9876543210"),
        Err(PersistenceError::GenerationMismatch)
    ));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();

    // A Restore rotates the generation through another connection.
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE app_meta SET value = ?2 WHERE key = ?1",
            [GENERATION_KEY, "fedcba9876543210fedcba9876543210"],
        )
        .unwrap();

    let mut ran = false;
    let refused = store.write(|w| {
        ran = true;
        w.insert_operation(&operation(1))
    });
    assert!(matches!(refused, Err(PersistenceError::GenerationMismatch)));
    assert!(!ran, "nothing runs against the replaced database");
    assert_eq!(
        store.generation(),
        GENERATION,
        "the new generation is not adopted"
    );
    assert!(store.operation(&id(1)).unwrap().is_none());
    store.close().unwrap();
}

fn outcome(state: ItemState) -> ItemOutcome {
    ItemOutcome {
        state,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending: true,
        detail: None,
    }
}

/// Writes a receipt as the Node.js registration transaction does.
fn receipt(path: &Path, op: &OperationId, round: u32, permit: &str, reply: &str) {
    Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO native_registration_receipts
                (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, ?4, 1)",
            rusqlite::params![op.as_str(), round, permit, reply],
        )
        .unwrap();
}

fn members(store: &Store, op: &OperationId) -> Vec<(u32, Option<u32>)> {
    store
        .items(op)
        .unwrap()
        .iter()
        .map(|item| (item.ordinal, item.registered_round))
        .collect()
}

#[test]
fn registration_rounds_are_fixed_and_settle_only_from_receipts() {
    use super::registration::RoundSettlement;

    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let op = id(1);
    let states = [
        ItemState::Applied,
        ItemState::Applied,
        ItemState::Uncertain,
        ItemState::NotApplied,
        ItemState::Planned,
    ];
    store
        .write(|w| {
            w.insert_operation(&NewOperation {
                registration_context: Some(r#"{"project":7}"#.to_owned()),
                ..operation(1)
            })?;
            w.advance(&op, Phase::Preparing, Phase::Executing)?;
            for (ordinal, state) in (0u32..).zip(states) {
                w.insert_item(
                    &op,
                    &NewItem {
                        registration_context: Some(format!(r#"{{"n":{ordinal}}}"#)),
                        ..item(
                            ordinal,
                            Effect::Publish,
                            &format!("Final/{ordinal}.cbz"),
                            None,
                        )
                    },
                )?;
                if state != ItemState::Planned {
                    w.record_item(&op, ordinal, &outcome(state))?;
                }
            }
            Ok(())
        })
        .unwrap();

    // Round 1 holds exactly the applied items, despite the uncertain one.
    let first = store.write(|w| w.issue_registration(&op)).unwrap().unwrap();
    assert_eq!((first.round, first.generation.as_str()), (1, GENERATION));
    assert!(records::is_hex128(&first.permit_token));
    assert!(first.to_json().to_string().len() < 200);
    let issued = store.operation(&op).unwrap().unwrap();
    assert_eq!(issued.phase, Phase::Registering);
    assert_eq!(
        issued.permit_token.as_deref(),
        Some(first.permit_token.as_str())
    );
    assert_eq!(
        issued.registration_context.as_deref(),
        Some(r#"{"project":7}"#)
    );
    let round_one = vec![(0, Some(1)), (1, Some(1)), (2, None), (3, None), (4, None)];
    assert_eq!(members(&store, &op), round_one);

    // While round 1 is unconfirmed no other round can be issued, and an item
    // that becomes applied meanwhile does not join it.
    assert!(matches!(
        store.write(|w| w.issue_registration(&op)),
        Err(PersistenceError::Conflict(_))
    ));
    store
        .write(|w| w.record_item(&op, 2, &outcome(ItemState::Applied)))
        .unwrap();
    assert_eq!(members(&store, &op), round_one);

    // Without a receipt the round is not committed and stays retryable.
    let settle = |store: &mut Store, round, next, refused| {
        store.settle_registration(&op, round, next, refused)
    };
    assert_eq!(
        settle(&mut store, 1, Phase::Executing, false).unwrap(),
        RoundSettlement::Uncommitted
    );
    assert_eq!(
        store.operation(&op).unwrap().unwrap().phase,
        Phase::Registering
    );
    assert!(matches!(
        settle(&mut store, 2, Phase::Executing, false),
        Err(PersistenceError::Conflict(_))
    ));

    // The reply is lost and the worker restarts: the round is reconstructed
    // unchanged and settles from the receipt the transaction committed.
    receipt(&path, &op, 1, &first.permit_token, r#"{"registered":2}"#);
    store.close().unwrap();
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    assert_eq!(store.registering().unwrap(), vec![first.clone()]);
    let committed = RoundSettlement::Committed {
        reply: r#"{"registered":2}"#.to_owned(),
        unsettled: None,
    };

    // The receipt is the committed registration even when moving the
    // operation on then fails: the operation stays registering for the
    // same receipt to settle it later.
    let advance = Connection::open(&path).unwrap();
    advance
        .execute_batch(
            "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
             BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
        )
        .unwrap();
    match settle(&mut store, 1, Phase::Executing, false).unwrap() {
        RoundSettlement::Committed { reply, unsettled } => {
            assert_eq!(reply, r#"{"registered":2}"#);
            assert!(unsettled.unwrap().contains("advance refused"));
        }
        RoundSettlement::Uncommitted => panic!("an established receipt was lost"),
    }
    assert_eq!(store.registering().unwrap(), vec![first.clone()]);
    advance.execute_batch("DROP TRIGGER refuse_advance").unwrap();
    drop(advance);

    assert_eq!(
        settle(&mut store, 1, Phase::Executing, false).unwrap(),
        committed
    );
    assert_eq!(
        settle(&mut store, 1, Phase::Cleanup, false).unwrap(),
        committed,
        "a settled round settles again without change"
    );
    assert_eq!(
        store.operation(&op).unwrap().unwrap().phase,
        Phase::Executing
    );
    assert!(store.registering().unwrap().is_empty());
    let items = store.items(&op).unwrap();
    assert!(
        items.iter().all(|item| item.pending),
        "pending protection is kept"
    );
    assert_eq!(items[0].state, ItemState::Applied);

    // The later round holds only the newly applied item.
    let second = store.write(|w| w.issue_registration(&op)).unwrap().unwrap();
    assert_eq!(second.round, 2);
    assert_ne!(second.permit_token, first.permit_token);
    assert_eq!(
        members(&store, &op),
        vec![
            (0, Some(1)),
            (1, Some(1)),
            (2, Some(2)),
            (3, None),
            (4, None)
        ]
    );

    // A definite refusal keeps every record and moves to attention; the
    // refused round blocks any further round until recovery decides.
    assert_eq!(
        settle(&mut store, 2, Phase::Executing, true).unwrap(),
        RoundSettlement::Uncommitted
    );
    let refused = store.operation(&op).unwrap().unwrap();
    assert_eq!(
        (refused.phase, refused.registration_round),
        (Phase::Attention, 2)
    );
    assert_eq!(store.items(&op).unwrap()[2].state, ItemState::Applied);
    store
        .write(|w| w.record_item(&op, 4, &outcome(ItemState::Applied)))
        .unwrap();
    assert!(matches!(
        store.write(|w| w.issue_registration(&op)),
        Err(PersistenceError::Conflict(_))
    ));

    // Nothing eligible: no permit and no phase change.
    let idle = id(2);
    store
        .write(|w| {
            w.insert_operation(&operation(2))?;
            w.advance(&idle, Phase::Preparing, Phase::Executing)?;
            w.insert_item(&idle, &item(0, Effect::Publish, "Final/x.cbz", None))?;
            w.record_item(&idle, 0, &outcome(ItemState::Uncertain))
        })
        .unwrap();
    assert_eq!(store.write(|w| w.issue_registration(&idle)).unwrap(), None);
    assert_eq!(
        store.operation(&idle).unwrap().unwrap().phase,
        Phase::Executing
    );

    // A record of another database generation, such as one restored from an
    // older snapshot, never authorizes a round and is not offered for
    // settlement.
    let restored = id(3);
    let other = "fedcba9876543210fedcba9876543210";
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO native_operations
            (operation_id, generation, label, root_label, private_dir, phase,
             registration_round, permit_token, created_at, updated_at)
         VALUES (?1, ?2, 'Archive', 'projects', 'p', 'registering', 1, ?2, 1, 1)",
        [restored.as_str(), other],
    )
    .unwrap();
    assert!(matches!(
        store.write(|w| w.settle_registration(&restored, 1, Phase::Executing, false)),
        Err(PersistenceError::Conflict(_))
    ));
    assert!(store.registering().unwrap().is_empty());

    // After the database generation rotates, nothing is issued or settled.
    conn.execute(
        "UPDATE app_meta SET value = ?2 WHERE key = ?1",
        [GENERATION_KEY, other],
    )
    .unwrap();
    assert!(matches!(
        store.write(|w| w.issue_registration(&idle)),
        Err(PersistenceError::GenerationMismatch)
    ));
    assert!(matches!(
        settle(&mut store, 1, Phase::Executing, false),
        Err(PersistenceError::GenerationMismatch)
    ));
    drop(conn);
    store.close().unwrap();
}
