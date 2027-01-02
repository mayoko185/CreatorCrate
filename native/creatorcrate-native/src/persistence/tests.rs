use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::records::*;
use super::*;
use crate::filesystem::workspace::tests::Scratch;

pub(crate) const GENERATION: &str = "0123456789abcdef0123456789abcdef";
/// The WAL-reset corruption bug is fixed in SQLite 3.51.3 and later
/// (https://sqlite.org/wal.html, "The WAL-Reset Bug").
const WAL_RESET_FIX: i32 = 3_051_003;

/// The tables of the application that Recovery Details counts, empty.
pub(crate) const LEGACY_TABLES: &str = "CREATE TABLE processing_recovery_mutation_groups (group_id TEXT PRIMARY KEY, project_id INTEGER NOT NULL);
    CREATE TABLE processing_recovery_evidence (evidence_id TEXT PRIMARY KEY, project_id INTEGER NOT NULL);";

/// A disposable database shaped like the application's: WAL mode, the
/// `app_meta` table of migration 001 holding a database generation, and
/// [`LEGACY_TABLES`].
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
    conn.execute_batch(LEGACY_TABLES).unwrap();
    if let Some(sql) = schema {
        conn.execute_batch(sql).unwrap();
    }
    path
}

/// A disposable database with the real application schema: every
/// `migrations/*.sql` file of the repository applied in order, each in its
/// own transaction with foreign keys off, as the initializer applies them,
/// then the database generation and `schema`. For the catalogue rows a
/// generated-output admission reads.
pub(crate) fn application_database(scratch: &Scratch, name: &str, schema: Option<&str>) -> PathBuf {
    let path = scratch.path.join(name);
    let conn = Connection::open(&path).unwrap();
    let _: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .unwrap();
    // Migration 034 validates the project option catalogue through a function
    // the application registers; a fresh database holds only the valid
    // default catalogue (as in `recovery::legacy::tests`).
    conn.create_scalar_function(
        "is_project_option_catalogue_v1_valid",
        1,
        rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(1),
    )
    .unwrap();
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&migrations)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| file.extension().is_some_and(|extension| extension == "sql"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no migrations at {}", migrations.display());
    for file in files {
        let sql = std::fs::read_to_string(&file).unwrap();
        conn.execute_batch(&format!("BEGIN; {sql}\nCOMMIT;"))
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    }
    conn.execute(
        "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)",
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

/// Successive bounded batches read exactly the unsettled selection, in its
/// order, across operations created in the same millisecond; a batch from a
/// key includes that operation only when asked to.
#[test]
fn unsettled_batches_read_the_selection_in_order_with_bounded_memory() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    for n in 1..=5 {
        store.write(|w| w.insert_operation(&operation(n))).unwrap();
    }
    for (n, at) in [(1, 100), (2, 100), (3, 100), (4, 50), (5, 200)] {
        store
            .conn
            .execute(
                "UPDATE native_operations SET created_at = ?1 WHERE operation_id = ?2",
                rusqlite::params![at, id(n).as_str()],
            )
            .unwrap();
    }
    let ids = |records: Vec<OperationRecord>| -> Vec<OperationId> {
        records.into_iter().map(|record| record.id).collect()
    };
    let all = ids(store.unsettled(Some(7), "projects").unwrap());
    assert_eq!(all, [id(4), id(1), id(2), id(3), id(5)]);
    let mut read = Vec::new();
    let mut from: Option<(i64, OperationId)> = None;
    loop {
        let batch = store
            .unsettled_batch(Some(7), "projects", from.as_ref().map(|(at, id)| (*at, id)), false, 2)
            .unwrap();
        let exhausted = batch.len() < 2;
        if let Some(last) = batch.last() {
            from = Some((last.created_at, last.id.clone()));
        }
        read.extend(ids(batch));
        if exhausted {
            break;
        }
    }
    assert_eq!(read, all);
    let resumed = store
        .unsettled_batch(Some(7), "projects", Some((100, &id(2))), true, 2)
        .unwrap();
    assert_eq!(ids(resumed), [id(2), id(3)]);
    let after = store
        .unsettled_batch(Some(7), "projects", Some((100, &id(2))), false, 8)
        .unwrap();
    assert_eq!(ids(after), [id(3), id(5)]);
    assert!(store.unsettled_batch(Some(8), "projects", None, false, 8).unwrap().is_empty());
}

/// A planning read finds one item by ordinal from any position, keeps of a
/// neighbour only what the neighbour rules read, of an item read whole its
/// registration context only where it is the marker asked for, and refuses
/// a path beyond its bound instead of reading it.
#[test]
fn a_planning_read_keeps_one_bounded_item() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    let op = id(1);
    let (large, marker) = ("c".repeat(15 << 10), r#"{"marker":1}"#);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            for (ordinal, context) in [(0, large.as_str()), (2, marker), (5, large.as_str())] {
                let mut new = item(ordinal, Effect::Move, &format!("a/{ordinal}"), Some("from"));
                new.registration_context = Some(context.to_owned());
                w.insert_item(&op, &new)?;
            }
            w.insert_item(&op, &item(7, Effect::Publish, &"p".repeat(64), None))
        })
        .unwrap();
    let neighbour = store
        .write(|w| w.planning_item(&op, At::After(0), Kept::Neighbour, marker, 64))
        .unwrap()
        .unwrap();
    assert_eq!((neighbour.effect, neighbour.path.as_str(), neighbour.state), (Effect::Move, "a/2", ItemState::Planned));
    assert!(neighbour.stage_name.is_none() && neighbour.detail.is_none() && neighbour.legacy.is_none());
    let mut found = |at: At, kept: Kept, max: usize| {
        store
            .write(|w| w.planning_item(&op, at, kept, marker, max))
            .map(|item| item.map(|item| (item.ordinal, item.source_path, item.registration_context)))
    };
    let from = |s: &str| Some(s.to_owned());
    assert_eq!(found(At::From(0), Kept::Whole, 64).unwrap(), Some((0, from("from"), None)));
    assert_eq!(found(At::From(1), Kept::Whole, 64).unwrap(), Some((2, from("from"), from(marker))));
    assert_eq!(found(At::After(2), Kept::Whole, 64).unwrap(), Some((5, from("from"), None)));
    assert_eq!(found(At::Before(5), Kept::Neighbour, 64).unwrap(), Some((2, None, None)));
    assert_eq!(found(At::Before(0), Kept::Neighbour, 64).unwrap(), None);
    assert_eq!(found(At::After(7), Kept::Whole, 64).unwrap(), None);
    assert!(matches!(found(At::From(7), Kept::Neighbour, 63), Err(PersistenceError::Conflict(_))));
    assert!(matches!(found(At::From(0), Kept::Whole, 3), Err(PersistenceError::Conflict(_))));
    assert_eq!(found(At::From(7), Kept::Neighbour, 64).unwrap().map(|item| item.0), Some(7));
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

    // REG-02: the earlier candidate, without the refusal table, is
    // incompatible and is not completed by opening it: the migration that
    // adopts the schema must contain the refusal table unchanged.
    let (earlier, refusals) = schema::EFFECTS_SQL
        .split_once("-- The authoritative refusal of a generated operation's round")
        .expect("the refusal table is the candidate's last object");
    assert!(refusals.contains("CREATE TABLE native_registration_refusals"));
    let earlier = database(&scratch, "earlier.db", Some(earlier));
    assert!(matches!(
        open(&earlier),
        PersistenceError::SchemaIncompatible(_)
    ));
    let refusal_table: i64 = Connection::open(&earlier)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'native_registration_refusals'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(refusal_table, 0, "a refused open must not create tables");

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

/// REG-05: a database holding exactly the schema before registration
/// identities is recognised; a connection that may write for its generation
/// upgrades it once, in one transaction, and the upgraded database reopens
/// as current. Plain and read-only opens never upgrade it, another
/// generation's opener leaves it untouched, and a partial or altered
/// upgrade is incompatible, never completed.
#[test]
fn the_prior_schema_is_upgraded_only_by_its_generations_writers() {
    let scratch = Scratch::new();
    let (prior, upgrade) = schema::EFFECTS_SQL
        .split_once("-- registration identities (REG-05):")
        .expect("the candidate carries its upgrade marker");
    assert!(upgrade.contains("CREATE TABLE native_registration_identities"));
    assert!(!prior.contains("CREATE TABLE native_registration_identities"));
    // A database from before registration identities also predates the
    // `create_directory` effect (L3-D1): its item CHECK is the earlier list.
    let earlier = prior.replacen(", 'create_directory'", "", 1);
    assert_ne!(earlier, prior);
    let prior = earlier.as_str();
    let identities = |path: &Path| -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE tbl_name = 'native_registration_identities'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    let path = database(&scratch, "prior.db", Some(prior));
    Store::open(&path).unwrap().close().unwrap();
    Store::open_reader(&path, GENERATION).unwrap().close().unwrap();
    assert_eq!(identities(&path), 0, "plain and read-only opens never upgrade");
    assert!(matches!(
        Store::open_expecting(&path, "fedcba9876543210fedcba9876543210").err(),
        Some(PersistenceError::GenerationMismatch)
    ));
    assert_eq!(identities(&path), 0, "another generation's opener never upgrades");

    Store::open_writer(&path, GENERATION).unwrap().close().unwrap();
    assert!(identities(&path) > 0, "the writer upgraded the prior schema");
    let upgraded = Connection::open(&path).unwrap();
    assert_eq!(schema::validate(&upgraded).unwrap(), schema::Shape::Current);
    drop(upgraded);
    for _ in 0..2 {
        Store::open_expecting(&path, GENERATION).unwrap().close().unwrap();
        Store::open_writer(&path, GENERATION).unwrap().close().unwrap();
    }

    let expecting = database(&scratch, "expecting.db", Some(prior));
    Store::open_expecting(&expecting, GENERATION).unwrap().close().unwrap();
    assert_eq!(
        schema::validate(&Connection::open(&expecting).unwrap()).unwrap(),
        schema::Shape::Current
    );

    // A partial or altered upgrade is neither prior nor current.
    let altered = upgrade.replace("entity_id >= 1", "entity_id >= 0");
    assert_ne!(altered, upgrade);
    for (name, sql) in [
        ("altered.db", format!("{prior}--{altered}")),
        ("partial.db", format!("{prior}CREATE TABLE native_registration_identities (operation_id TEXT);")),
    ] {
        let path = database(&scratch, name, Some(&sql));
        assert!(matches!(
            Store::open_writer(&path, GENERATION).err(),
            Some(PersistenceError::SchemaIncompatible(_))
        ));
    }

    // The upgrade confirms, inside its own transaction, the generation it
    // was opened for: a rotated generation is refused with nothing written.
    let rotated = database(&scratch, "rotated.db", Some(prior));
    let mut conn = Connection::open(&rotated).unwrap();
    assert!(matches!(schema::upgrade(&mut conn, "fedcba9876543210fedcba9876543210"), Err(PersistenceError::GenerationMismatch)));
    drop(conn);
    assert_eq!(identities(&rotated), 0, "a refused upgrade writes nothing");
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
                if state == ItemState::Planned {
                    // Admitted, so possibly issued: still planned and pending.
                    w.admit_item(&op, ordinal)?;
                } else {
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

#[test]
fn records_a_planned_outcome_once_and_recognizes_its_replay() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    let op = id(1);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            w.insert_item(&op, &item(0, Effect::Publish, "Final/a.cbz", None))?;
            w.insert_item(&op, &item(1, Effect::Publish, "Final/b.cbz", None))?;
            w.advance(&op, Phase::Preparing, Phase::Executing)?;
            w.admit_item(&op, 0)
        })
        .unwrap();
    let applied = outcome(ItemState::Applied);

    assert_eq!(
        store.write(|w| w.record_outcome(&op, 0, &applied)).unwrap(),
        Recording::Recorded
    );
    // A replay, as after a commit whose confirmation was lost, changes
    // nothing and is recognized.
    assert_eq!(
        store.write(|w| w.record_outcome(&op, 0, &applied)).unwrap(),
        Recording::AlreadyRecorded
    );
    // A different outcome never overwrites the established one.
    let uncertain = outcome(ItemState::Uncertain);
    assert!(matches!(
        store.write(|w| w.record_outcome(&op, 0, &uncertain)),
        Err(PersistenceError::Conflict(_))
    ));
    assert!(matches!(
        store.write(|w| w.record_outcome(&op, 9, &applied)),
        Err(PersistenceError::Conflict(_))
    ));
    let items = store.items(&op).unwrap();
    assert_eq!(items[0].state, ItemState::Applied);
    assert!(items[0].pending);
    assert_eq!(items[1].state, ItemState::Planned);
    let later = store.write(|w| w.items_in(&op, 1, 2)).unwrap();
    assert_eq!(later.iter().map(|i| i.ordinal).collect::<Vec<_>>(), [1]);
    store.close().unwrap();
}

/// E2C1-C1-R1 R1-F1, assignment §9 and §13 F: recording an outcome compares
/// every recorded fact in SQLite. Exactly the same outcome is recognized as
/// already recorded; an outcome differing in any one fact (state, stage
/// location or length, retention slot or kind, protection, detail, an
/// absent value included) conflicts and changes nothing; a registration
/// round member's state stays fixed; a missing item conflicts. Recording,
/// its replay and the generation check of the transaction around it copy
/// nothing out of a row: the application makes no allocation on this
/// thread for them (rusqlite included; SQLite's own allocator is not
/// counted), and a refusal makes one, its bounded text.
#[test]
fn recording_compares_every_fact_in_sqlite_and_copies_no_row() {
    use crate::allocations::calls;
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    let op = id(1);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            for ordinal in 0..3 {
                w.insert_item(&op, &item(ordinal, Effect::Publish, &format!("Final/{ordinal}.cbz"), None))?;
            }
            w.advance(&op, Phase::Preparing, Phase::Executing)?;
            (0..3).try_for_each(|ordinal| w.admit_item(&op, ordinal))
        })
        .unwrap();
    let full = ItemOutcome {
        state: ItemState::Applied,
        stage_name: Some("ws-1/stage-1".to_owned()),
        stage_length: Some(42),
        retained_slot: Some("slot-1".to_owned()),
        retained_kind: Some(RetainedKind::File),
        pending: true,
        detail: Some("published".to_owned()),
    };
    let (recorded, made) = match store.attempt(|w| Ok(calls(|| w.record_outcome(&op, 0, &full)))) {
        Attempted::Committed(measured) => measured,
        other => panic!("{other:?}"),
    };
    assert_eq!(recorded.unwrap(), Recording::Recorded);
    assert_eq!(made, 0, "recording allocates nothing on this thread");
    let (replayed, made) = match store.attempt(|w| Ok(calls(|| w.record_outcome(&op, 0, &full)))) {
        Attempted::Committed(measured) => measured,
        other => panic!("{other:?}"),
    };
    assert_eq!(replayed.unwrap(), Recording::AlreadyRecorded);
    assert_eq!(made, 0, "recognizing a replay allocates nothing on this thread");
    let (attempted, made) = calls(|| store.attempt(|_| Ok(())));
    assert!(matches!(attempted, Attempted::Committed(())));
    assert_eq!(made, 0, "a transaction's generation check allocates nothing on this thread");

    let before = store.items(&op).unwrap();
    let variants: [(&str, fn(&mut ItemOutcome)); 10] = [
        ("state", |o| o.state = ItemState::Uncertain),
        ("stage name", |o| o.stage_name = Some("ws-1/stage-2".to_owned())),
        ("absent stage", |o| (o.stage_name, o.stage_length) = (None, None)),
        ("stage length", |o| o.stage_length = Some(43)),
        ("slot", |o| o.retained_slot = Some("slot-2".to_owned())),
        ("absent slot", |o| (o.retained_slot, o.retained_kind) = (None, None)),
        ("kind", |o| o.retained_kind = Some(RetainedKind::Directory)),
        ("protection", |o| o.pending = false),
        ("detail", |o| o.detail = Some("published elsewhere".to_owned())),
        ("absent detail", |o| o.detail = None),
    ];
    for (fact, change) in variants {
        let mut other = clone_outcome(&full);
        change(&mut other);
        let (refused, made) = match store.attempt(|w| Ok(calls(|| w.record_outcome(&op, 0, &other)))) {
            Attempted::Committed(measured) => measured,
            attempted => panic!("{fact}: {attempted:?}"),
        };
        let Err(PersistenceError::Conflict(text)) = refused else {
            panic!("{fact}: {refused:?}");
        };
        assert!(text.contains("item 0 of") && text.contains("already holds the outcome applied"), "{fact}: {text}");
        assert_eq!(made, 1, "{fact}: only the refusal's bounded text");
    }
    assert_eq!(store.items(&op).unwrap(), before, "nothing was overwritten");

    // A round member's state is fixed while its round can still commit.
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE native_operation_items SET registered_round = 1 WHERE operation_id = ?1 AND ordinal = 1",
        [op.as_str()],
    )
    .unwrap();
    let fixed = store.write(|w| w.record_outcome(&op, 1, &full));
    assert!(
        matches!(&fixed, Err(PersistenceError::Conflict(text)) if text.contains("registration round member")),
        "{fixed:?}"
    );
    let missing = store.write(|w| w.record_outcome(&op, 9, &full));
    assert!(
        matches!(&missing, Err(PersistenceError::Conflict(text)) if text.contains("does not exist")),
        "{missing:?}"
    );
    let unrecorded = &store.items(&op).unwrap()[1..];
    assert!(unrecorded.iter().all(|item| item.state == ItemState::Planned && item.pending));
    // An outcome with no optional fact recorded and recognized as such.
    let bare = outcome(ItemState::NotApplied);
    assert_eq!(store.write(|w| w.record_outcome(&op, 2, &bare)).unwrap(), Recording::Recorded);
    assert_eq!(store.write(|w| w.record_outcome(&op, 2, &bare)).unwrap(), Recording::AlreadyRecorded);
    drop(conn);
    store.close().unwrap();
}

/// The paths `watch` was told of.
fn published(watch: &super::holds::Watch) -> Vec<String> {
    let mut paths = Vec::new();
    assert!(watch.visit(|path| {
        paths.push(path.to_owned());
        true
    }));
    paths
}

/// Every write that makes an item pending tells the watches of its paths,
/// only once its transaction committed: also one that renews a protection
/// released before, and one that records an outcome of an item never
/// admitted. One rolled back, or that leaves an item released, tells nothing.
#[test]
fn every_write_that_makes_an_item_pending_is_published_once_it_committed() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    let op = id(1);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            w.advance(&op, Phase::Preparing, Phase::Executing)?;
            for ordinal in 0..6 {
                w.insert_item(&op, &item(ordinal, Effect::Capture, &format!("dir/{ordinal}.png"), None))?;
            }
            w.insert_item(&op, &item(6, Effect::Move, "to.png", Some("from.png")))
        })
        .unwrap();
    let released = || ItemOutcome { pending: false, ..outcome(ItemState::NotApplied) };
    let held = || outcome(ItemState::Applied);
    type Writing<'a> = Box<dyn Fn(&Write<'_>) -> Result<(), PersistenceError> + 'a>;
    let writes: [(&str, Writing<'_>, &[&str]); 6] = [
        ("one item", Box::new(|w| w.record_item(&op, 0, &held())), &["dir/0.png"]),
        ("a run of items", Box::new(|w| w.record_items(&op, 1..4, &held())), &["dir/1.png", "dir/2.png", "dir/3.png"]),
        ("a transition", Box::new(|w| w.transition_item(&op, 4, &released(), &held()).map(|_| ())), &["dir/4.png"]),
        ("an outcome", Box::new(|w| w.record_outcome(&op, 5, &held()).map(|_| ())), &["dir/5.png"]),
        ("an admission", Box::new(|w| w.admit_item(&op, 6)), &["to.png", "from.png"]),
        ("both ends", Box::new(|w| w.record_item(&op, 6, &held())), &["to.png", "from.png"]),
    ];
    store.write(|w| w.record_items(&op, 0..5, &released())).unwrap();
    for (what, write, paths) in &writes {
        let watch = store.watch_holds(7, "projects", 4096).unwrap();
        let elsewhere = store.watch_holds(8, "projects", 4096).unwrap();
        let undone = || PersistenceError::Conflict("undone".to_owned());
        assert!(store.write(|w| write(w).and_then(|()| Err::<(), _>(undone()))).is_err());
        assert!(matches!(store.attempt(|w| write(w).and_then(|()| Err::<(), _>(undone()))), Attempted::NotCommitted(_)));
        assert!(published(&watch).is_empty(), "{what}: rolled back");
        store
            .write(|w| {
                write(w)?;
                assert!(published(&watch).is_empty(), "{what}: before the commit");
                Ok(())
            })
            .unwrap();
        assert_eq!(published(&watch), *paths, "{what}");
        assert!(published(&elsewhere).is_empty(), "{what}: another project");
    }

    // Released, and its protection renewed.
    let watch = store.watch_holds(7, "projects", 4096).unwrap();
    store.write(|w| w.record_items(&op, 0..7, &released())).unwrap();
    assert!(published(&watch).is_empty(), "a release protects nothing");
    assert!(matches!(store.attempt(|w| w.record_items(&op, 2..4, &held())), Attempted::Committed(())));
    assert_eq!(published(&watch), ["dir/2.png", "dir/3.png"]);
    // What refuses a run, or an item, tells nothing of what it had changed.
    assert!(store.write(|w| w.record_items(&op, 5..9, &held())).is_err());
    assert!(store.write(|w| w.record_item(&op, 9, &held())).is_err());
    assert_eq!(published(&watch).len(), 2);
    store.close().unwrap();
}

fn clone_outcome(outcome: &ItemOutcome) -> ItemOutcome {
    ItemOutcome {
        state: outcome.state,
        stage_name: outcome.stage_name.clone(),
        stage_length: outcome.stage_length,
        retained_slot: outcome.retained_slot.clone(),
        retained_kind: outcome.retained_kind,
        pending: outcome.pending,
        detail: outcome.detail.clone(),
    }
}

/// E2C2-C1-R1 M2, assignment §7 and §13 G: a database generation marker that
/// is missing, malformed or not text invalidates the store's authority as a
/// retired generation does, never as one operation's failure; configuration
/// and schema refusals are the store's too. One operation's conflict or
/// constraint is its own. A transaction refuses each before its body runs.
#[test]
fn an_invalid_generation_marker_is_the_stores_authority() {
    for error in [PersistenceError::GenerationInvalid, PersistenceError::GenerationMismatch] {
        assert_eq!(error.class(), Failure::Generation, "{error}");
    }
    for error in [
        PersistenceError::Configuration("journal_mode".to_owned()),
        PersistenceError::SchemaMissing,
        PersistenceError::SchemaIncompatible("a column".to_owned()),
    ] {
        assert_eq!(error.class(), Failure::Configuration, "{error}");
    }
    for class in [Failure::Generation, Failure::Configuration] {
        assert!(class.invalidates_store() && !class.recoverable(), "{class:?}");
    }
    let local = [
        PersistenceError::Conflict("another outcome".to_owned()),
        PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
            None,
        )),
    ];
    for error in local {
        assert!(!error.class().invalidates_store(), "{error}");
    }

    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let conn = Connection::open(&path).unwrap();
    let set = |value: rusqlite::types::Value| {
        conn.execute(
            "UPDATE app_meta SET value = ?2 WHERE key = ?1",
            rusqlite::params![GENERATION_KEY, value],
        )
        .unwrap();
    };
    let ran = std::cell::Cell::new(false);
    let attempt = |store: &mut Store| {
        ran.set(false);
        store.attempt(|w| {
            ran.set(true);
            w.insert_operation(&operation(1))
        })
    };
    for (value, expected) in [
        (rusqlite::types::Value::Text("not a generation".to_owned()), "invalid"),
        (rusqlite::types::Value::Text(GENERATION.to_uppercase()), "invalid"),
        (rusqlite::types::Value::Integer(7), "invalid"),
        (rusqlite::types::Value::Text("fedcba9876543210fedcba9876543210".to_owned()), "mismatch"),
    ] {
        set(value);
        let attempted = attempt(&mut store);
        let found = match &attempted {
            Attempted::NotCommitted(PersistenceError::GenerationInvalid) => "invalid",
            Attempted::NotCommitted(PersistenceError::GenerationMismatch) => "mismatch",
            other => panic!("{other:?}"),
        };
        assert_eq!(found, expected);
        assert!(!ran.get(), "refused before its body");
    }
    conn.execute("DELETE FROM app_meta WHERE key = ?1", [GENERATION_KEY]).unwrap();
    assert!(matches!(attempt(&mut store), Attempted::NotCommitted(PersistenceError::GenerationInvalid)));
    assert!(matches!(store.read(|_| ()), Err(PersistenceError::GenerationInvalid)));
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
        [GENERATION_KEY, GENERATION],
    )
    .unwrap();
    assert!(matches!(attempt(&mut store), Attempted::Committed(())));
    assert!(ran.get());
    drop(conn);
    store.close().unwrap();
}

/// E2C1-C1-R1 R1-F2, assignment §10 and §13 H: the completion guard's
/// question (is any item of the never-attempted range admitted or holding
/// an outcome?) is one search of a range of the items' primary key that
/// stops at the first such item; it reads no row of a range that holds
/// none, however long, and so makes no allocation on this thread for one.
#[test]
fn the_completion_guard_searches_one_key_range_and_stops_at_the_first_attempted_item() {
    use crate::allocations::calls;
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    let plan: Vec<String> = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {}", records::FIRST_ATTEMPTED))
        .unwrap()
        .query_map(rusqlite::params![id(1).as_str(), 0, 10], |row| row.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(plan.len(), 1, "{plan:?}");
    assert!(
        plan[0].starts_with("SEARCH native_operation_items USING INDEX sqlite_autoindex_native_operation_items_1 (operation_id=? AND ordinal>? AND ordinal<?)"),
        "{plan:?}"
    );

    const ITEMS: u32 = 20_000;
    let op = id(1);
    store
        .write(|w| {
            w.insert_operation(&operation(1))?;
            for ordinal in 0..ITEMS {
                w.insert_item(&op, &item(ordinal, Effect::Publish, &format!("out/{ordinal}.zip"), None))?;
            }
            w.advance(&op, Phase::Preparing, Phase::Executing)
        })
        .unwrap();
    let (found, made) = match store.attempt(|w| Ok(calls(|| w.first_attempted(&op, 0..ITEMS)))) {
        Attempted::Committed(measured) => measured,
        other => panic!("{other:?}"),
    };
    assert_eq!(found.unwrap(), None);
    assert_eq!(made, 0, "a range of plans never admitted is searched without copying a row");
    // Admitted and recorded items, inside and outside the range.
    store
        .write(|w| {
            w.admit_item(&op, 10)?;
            w.admit_item(&op, 15_000)?;
            w.record_item(&op, 15_000, &outcome(ItemState::Applied))?;
            w.admit_item(&op, 19_999)
        })
        .unwrap();
    for (range, expected) in [
        (0..ITEMS, Some((10, ItemState::Planned, true))),
        (11..ITEMS, Some((15_000, ItemState::Applied, true))),
        (15_001..ITEMS, Some((19_999, ItemState::Planned, true))),
        (11..15_000, None),
        (15_001..19_999, None),
    ] {
        assert_eq!(store.write(|w| w.first_attempted(&op, range.clone())).unwrap(), expected, "{range:?}");
    }
    drop(conn);
    store.close().unwrap();
}

#[test]
fn only_writer_contention_is_transient() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open(&path).unwrap();
    store.set_busy_timeout(Duration::from_millis(20));
    let holder = Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let busy = store.write(|w| w.insert_operation(&operation(1))).unwrap_err();
    assert!(busy.transient(), "{busy}");
    holder.execute_batch("COMMIT").unwrap();
    store.write(|w| w.insert_operation(&operation(1))).unwrap();
    let conflict = store.write(|w| w.insert_operation(&operation(1))).unwrap_err();
    assert!(!conflict.transient(), "a constraint failure is not contention: {conflict}");
    assert!(!PersistenceError::GenerationMismatch.transient());
    assert!(!PersistenceError::Conflict("refused".to_owned()).transient());
    store.close().unwrap();
}

/// SQLite's read-only family (WP2-R1 F7): only a write-ahead log awaiting
/// recovery may pass; a database file moved from under the connection is
/// retired authority; every other read-only condition persists and is never
/// attempted again blindly.
#[test]
fn read_only_failures_are_classified_by_their_extended_code() {
    use rusqlite::ffi;
    let class = |extended: i32| {
        PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(ffi::Error::new(extended), None)).class()
    };
    assert_eq!(class(ffi::SQLITE_READONLY_RECOVERY), Failure::Wal);
    assert!(class(ffi::SQLITE_READONLY_RECOVERY).recoverable());
    assert_eq!(class(ffi::SQLITE_READONLY_DBMOVED), Failure::Generation);
    assert!(!class(ffi::SQLITE_READONLY_DBMOVED).recoverable());
    for code in [
        ffi::SQLITE_READONLY,
        ffi::SQLITE_READONLY_CANTLOCK,
        ffi::SQLITE_READONLY_ROLLBACK,
        ffi::SQLITE_READONLY_CANTINIT,
        ffi::SQLITE_READONLY_DIRECTORY,
    ] {
        assert_eq!(class(code), Failure::ReadOnly, "{code}");
        assert!(!class(code).recoverable());
        assert!(!class(code).reopens());
    }
}

/// As SQLite actually behaves in WAL mode: a write through a connection
/// whose database file was renamed away since it was opened is not refused
/// (no SQLITE_READONLY_DBMOVED) and reports its commit, which the generation
/// check, reading through that same connection, cannot tell apart; yet the
/// moved file, opened again, does not hold it, since the write-ahead log
/// stayed under the old name. A reported commit after a move proves nothing,
/// so a database replacement is fenced only by retiring every connection
/// first (AR-04), never by an error of the old connection.
#[test]
fn a_write_after_the_database_file_moved_is_not_refused_in_wal_mode() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let moved = scratch.path.join("moved.db");
    std::fs::rename(&path, &moved).unwrap();
    let attempted = store.attempt(|w| w.insert_operation(&operation(1)));
    assert!(matches!(attempted, Attempted::Committed(())), "{attempted:?}");
    store.close().unwrap();
    let moved = Store::open_expecting(&moved, GENERATION).unwrap();
    assert!(moved.operation(&id(1)).unwrap().is_none());
    moved.close().unwrap();
}

/// Runs `body` while counting the statements SQLite begins to run on the
/// store's connection (`SQLITE_TRACE_STMT`, its `BEGIN` and `COMMIT`
/// included) and the rows its statements change (`total_changes`): a
/// measurement of these tests only.
fn measured<T>(store: &mut Store, body: impl FnOnce(&mut Store) -> T) -> (T, u64, u64) {
    use std::ffi::{c_int, c_uint, c_void};
    use std::sync::atomic::{AtomicU64, Ordering};

    unsafe extern "C" fn started(_: c_uint, counter: *mut c_void, _: *mut c_void, _: *mut c_void) -> c_int {
        // SAFETY: `counter` is the counter registered below, which outlives
        // its registration.
        unsafe { (*counter.cast::<AtomicU64>()).fetch_add(1, Ordering::Relaxed) };
        0
    }
    /// Removes the callback however `body` ends, before the counter is gone.
    struct Registered(*mut rusqlite::ffi::sqlite3);
    impl Drop for Registered {
        fn drop(&mut self) {
            // SAFETY: the connection is open; this only removes the callback.
            unsafe { rusqlite::ffi::sqlite3_trace_v2(self.0, 0, None, std::ptr::null_mut()) };
        }
    }

    let counter = AtomicU64::new(0);
    let changes = store.conn.total_changes();
    // SAFETY: the handle is the store's open connection, used on this
    // thread only; the callback only increments `counter`, which outlives
    // the registration `Registered` removes.
    let db = unsafe { store.conn.handle() };
    let registered = Registered(db);
    unsafe {
        rusqlite::ffi::sqlite3_trace_v2(
            db,
            rusqlite::ffi::SQLITE_TRACE_STMT,
            Some(started),
            (&raw const counter).cast_mut().cast(),
        )
    };
    let value = body(store);
    drop(registered);
    (value, counter.load(Ordering::Relaxed), store.conn.total_changes() - changes)
}

/// D1 measurement, before and after: the intent, its replay and the
/// completion of operations of 16 and 256 planned items, recorded once the
/// way the transaction bodies used to (an origin lookup, an insertion and an
/// update of the operation per item; the whole stored plan read back for a
/// replay; one update and one touch per never-attempted item) and once by
/// the shared bodies. Both leave identical records. The shared bodies start
/// one statement per inserted item and a constant number otherwise, change
/// each item's row once, and replay without materializing the stored plan.
#[test]
fn intent_and_completion_transactions_work_once_per_item() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let mut measurements = Vec::new();
    for (pair, count) in [(0u8, 16usize), (1, 256)] {
        let items: Vec<crate::durable::ItemSpec> = (0..count)
            .map(|index| crate::durable::ItemSpec {
                effect: Effect::Publish,
                path: format!("out/{index}.zip"),
                source_path: None,
                registration_context: Some(format!("{index:05}{}", "c".repeat((15 << 10) - 5))),
            })
            .collect();
        let (before, after) = (id(10 + pair * 2), id(11 + pair * 2));
        store
            .write(|w| {
                w.insert_operation(&operation(10 + pair * 2))?;
                w.insert_operation(&operation(11 + pair * 2))
            })
            .unwrap();
        // What the completion records for an item never attempted.
        let tail = ItemOutcome {
            state: ItemState::NotApplied,
            stage_name: None,
            stage_length: None,
            retained_slot: None,
            retained_kind: None,
            pending: false,
            detail: Some("not attempted".to_owned()),
        };

        let ((), intent_before, intent_before_rows) = measured(&mut store, |store| {
            store
                .write(|w| {
                    w.operation(&before)?;
                    for (ordinal, item) in (0u32..).zip(&items) {
                        w.insert_item(
                            &before,
                            &NewItem {
                                ordinal,
                                effect: item.effect,
                                path: item.path.clone(),
                                source_path: item.source_path.clone(),
                                registration_context: item.registration_context.clone(),
                            },
                        )?;
                    }
                    w.advance(&before, Phase::Preparing, Phase::Executing)
                })
                .unwrap()
        });
        let ((), intent_after, intent_after_rows) =
            measured(&mut store, |store| store.write(|w| crate::durable::record_intent(w, &after, &items)).unwrap());

        let (materialized, replay_before, _) = measured(&mut store, |store| {
            store
                .write(|w| {
                    w.operation(&before)?;
                    let recorded = w.items(&before)?;
                    let text = |value: &Option<String>| value.as_ref().map_or(0, String::capacity);
                    Ok(recorded.capacity() * std::mem::size_of::<ItemRecord>()
                        + recorded
                            .iter()
                            .map(|item| {
                                item.operation_id.as_str().len()
                                    + item.path.capacity()
                                    + text(&item.source_path)
                                    + text(&item.registration_context)
                            })
                            .sum::<usize>())
                })
                .unwrap()
        });
        let ((), replay_after, replay_after_rows) =
            measured(&mut store, |store| store.write(|w| crate::durable::record_intent(w, &after, &items)).unwrap());
        assert_eq!(replay_after_rows, 0);

        let ((), completion_before, completion_before_rows) = measured(&mut store, |store| {
            store
                .write(|w| {
                    w.operation(&before)?;
                    assert!(w.first_attempted(&before, 0..count as u32)?.is_none());
                    for ordinal in 0..count as u32 {
                        w.record_item(&before, ordinal, &tail)?;
                    }
                    if w.issue_registration(&before)?.is_none() {
                        w.advance(&before, Phase::Executing, Phase::Cleanup)?;
                    }
                    Ok(())
                })
                .unwrap()
        });
        let (request, completion_after, completion_after_rows) = measured(&mut store, |store| {
            store
                .write(|w| crate::durable::record_completion(w, &after, Phase::Cleanup, [0..count]))
                .unwrap()
        });
        assert_eq!(request, None);

        let facts = |id: &OperationId| {
            let record = store.operation(id).unwrap().unwrap();
            let items: Vec<_> = store
                .items(id)
                .unwrap()
                .into_iter()
                .map(|item| (item.ordinal, item.effect, item.path, item.state, item.pending, item.detail, item.registration_context))
                .collect();
            (record.phase, record.registration_round, record.permit_token, items)
        };
        assert_eq!(facts(&before), facts(&after), "identical records");
        assert_eq!(facts(&after).0, Phase::Cleanup);

        assert_eq!(intent_before_rows, 2 * count as u64 + 1, "an insertion and a touch per item, then the phase");
        assert_eq!(intent_after_rows, count as u64 + 1, "an insertion per item, then the phase");
        assert_eq!(completion_before_rows, 2 * count as u64 + 1, "an update and a touch per item, then the phase");
        assert_eq!(completion_after_rows, count as u64 + 2, "one update of every item, one touch, then the phase");
        measurements.push((
            count,
            [intent_before, intent_after, replay_before, replay_after, completion_before, completion_after],
            materialized,
        ));
    }
    let [(small, small_statements, _), (large, large_statements, materialized)] = measurements[..] else {
        unreachable!("two measurements");
    };
    let growth = |index: usize| large_statements[index] - small_statements[index];
    let added = (large - small) as u64;
    assert_eq!(growth(0), 3 * added, "before: an origin lookup, an insertion and a touch per item");
    assert_eq!(growth(1), added, "after: one insertion per item");
    assert_eq!(growth(3), 0, "after: a replay runs a constant number of statements");
    assert_eq!(growth(4), 2 * added, "before: an update and a touch per never-attempted item");
    assert_eq!(growth(5), 0, "after: a completion runs a constant number of statements");
    for (count, statements, materialized) in &measurements {
        eprintln!(
            "D1 measured, {count} items: statements started (intent before/after {}/{}, replay before/after {}/{}, \
             completion before/after {}/{}); replay before materialized {materialized} bytes",
            statements[0], statements[1], statements[2], statements[3], statements[4], statements[5]
        );
    }
    assert!(materialized > large * (15 << 10), "{materialized}");
}

/// The items `0..count` of a plan, each with its own path.
fn plan_paths(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("out/{index}.zip")).collect()
}

/// The planned items of `paths`, asking `interruption` to stop as item
/// `at` is reached, while the loop that consumes them is under way.
fn planned_stopping_at<'p>(
    paths: &'p [String],
    at: usize,
    interruption: &'p Interruption,
) -> impl Iterator<Item = PlannedItem<'p>> + 'p {
    paths.iter().enumerate().map(move |(index, path)| {
        if index == at {
            interruption.request();
        }
        PlannedItem { effect: Effect::Publish, path, source_path: None, registration_context: None }
    })
}

fn interrupted_class<T: std::fmt::Debug>(attempted: Attempted<T>) -> Failure {
    match attempted {
        Attempted::NotCommitted(error) => error.class(),
        other => panic!("expected an attempt that did not commit, got {other:?}"),
    }
}

/// An attempt asked to stop while one of its substantial loops runs
/// observes it within one item, in `insert_plan`, `plan_matches` and the
/// diagnostic traversal of `record_items`: each fails with the interruption,
/// never with a refusal or a mismatch, before its commit, and its transaction
/// leaves nothing behind. Asked before it begins, an attempt issues nothing;
/// asked once its body has returned, it still stops before its commit. The
/// request is the attempt's own: the next attempt, not asked, commits.
#[test]
fn an_interruption_stops_the_substantial_loops_before_the_commit() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let paths = plan_paths(64);
    let interruption = Interruption::new();

    // Mid-loop: the loop itself stops at the next item, half the plan
    // inserted in the transaction, and nothing is committed.
    let class = interrupted_class(store.attempt_interruptible(&interruption, |w| {
        w.insert_operation(&operation(1))?;
        let stopped = w.insert_plan(&id(1), planned_stopping_at(&paths, 32, &interruption));
        assert!(matches!(&stopped, Err(error) if error.class() == Failure::Interrupted), "{stopped:?}");
        let inserted: i64 = w.conn.query_row(
            "SELECT count(*) FROM native_operation_items WHERE operation_id = ?1",
            [id(1).as_str()],
            |row| row.get(0),
        )?;
        assert_eq!(inserted, 32);
        stopped?;
        w.advance(&id(1), Phase::Preparing, Phase::Executing)
    }));
    assert_eq!(class, Failure::Interrupted);
    assert!(store.operation(&id(1)).unwrap().is_none());
    assert!(store.items(&id(1)).unwrap().is_empty());

    // Not asked again: the same work commits on the same connection.
    interruption.set(false);
    let committed = store.attempt_interruptible(&interruption, |w| {
        w.insert_operation(&operation(1))?;
        w.insert_plan(&id(1), planned_stopping_at(&paths, usize::MAX, &interruption))?;
        w.advance(&id(1), Phase::Preparing, Phase::Executing)
    });
    assert!(matches!(committed, Attempted::Committed(())), "{committed:?}");
    assert_eq!(store.items(&id(1)).unwrap().len(), 64);

    // A replay's comparison stopped half way is an interruption, not a
    // mismatch; an uninterrupted one still matches.
    let class = interrupted_class(store.attempt_interruptible(&interruption, |w| {
        let compared = w.plan_matches(&id(1), planned_stopping_at(&paths, 32, &interruption));
        assert!(matches!(&compared, Err(error) if error.class() == Failure::Interrupted), "{compared:?}");
        compared
    }));
    assert_eq!(class, Failure::Interrupted);
    interruption.set(false);
    let replayed = store.attempt_interruptible(&interruption, |w| w.plan_matches(&id(1), planned_stopping_at(&paths, usize::MAX, &interruption)));
    assert!(matches!(replayed, Attempted::Committed(true)), "{replayed:?}");

    // A range with missing items reaches the diagnostic traversal, which
    // stops instead of refusing the first missing item; the rows the bulk
    // statement changed are rolled back.
    let tail = outcome(ItemState::NotApplied);
    let class = interrupted_class(store.attempt_interruptible(&interruption, |w| {
        interruption.request();
        w.record_items(&id(1), 60..70, &tail)
    }));
    assert_eq!(class, Failure::Interrupted);
    interruption.set(false);
    let refused = store.attempt_interruptible(&interruption, |w| w.record_items(&id(1), 60..70, &tail));
    assert_eq!(interrupted_class(refused), Failure::Conflict, "the refusal itself is unchanged");
    assert!(store.items(&id(1)).unwrap().iter().all(|item| item.state == ItemState::Planned));

    // Asked once the body returned: no commit.
    let class = interrupted_class(store.attempt_interruptible(&interruption, |w| {
        w.insert_operation(&operation(2))?;
        interruption.request();
        Ok(())
    }));
    assert_eq!(class, Failure::Interrupted);
    assert!(store.operation(&id(2)).unwrap().is_none());

    // Asked before it begins: the body never runs and no transaction opens.
    let mut ran = false;
    let class = interrupted_class(store.attempt_interruptible(&interruption, |_| {
        ran = true;
        Ok(())
    }));
    assert_eq!((class, ran, store.conn.is_autocommit()), (Failure::Interrupted, false, true));
    interruption.set(false);
    let committed = store.attempt_interruptible(&interruption, |w| w.insert_operation(&operation(2)));
    assert!(matches!(committed, Attempted::Committed(())), "{committed:?}");
}

/// SQLite's own interruption, requested from another thread through the
/// store's handle while a statement executes inside an attempt, fails that
/// statement with `SQLITE_INTERRUPT`, classified as an interruption, and the
/// attempt's transaction leaves nothing behind. Requested while no
/// statement runs, SQLite discards it, so it never reaches a later attempt;
/// a handle of a closed connection reaches nothing, and the reopened
/// connection is unaffected. A commit an interruption follows stays
/// committed.
#[test]
fn sqlite_interrupts_a_statement_under_way_and_never_a_later_attempt() {
    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let (inside_tx, inside) = std::sync::mpsc::channel::<()>();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    // Waits, inside the statement that calls it, for the first row only.
    store
        .conn
        .create_scalar_function("pause", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
            let x: i64 = ctx.get(0)?;
            if x == 1 {
                let _ = inside_tx.send(());
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
            }
            Ok(x)
        })
        .unwrap();
    const PAUSING: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3)
                           SELECT sum(pause(x)) FROM c";
    let handle = store.interrupt_handle();
    let interruption = Interruption::new();
    let attempted = std::thread::scope(|scope| {
        let interrupter = &handle;
        scope.spawn(move || {
            inside.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            interrupter.interrupt();
            release.send(()).unwrap();
        });
        store.attempt_interruptible(&interruption, |w| {
            w.insert_operation(&operation(1))?;
            w.conn.query_row(PAUSING, [], |row| row.get::<_, i64>(0))?;
            Ok(())
        })
    });
    let Attempted::NotCommitted(PersistenceError::Sqlite(error)) = &attempted else {
        panic!("{attempted:?}");
    };
    assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::OperationInterrupted));
    assert!(matches!(error, rusqlite::Error::SqliteFailure(_, Some(_))), "SQLite's own interruption: {error:?}");
    assert!(!interruption.requested(), "the flag played no part");
    assert!(store.operation(&id(1)).unwrap().is_none());

    // Requested between attempts: discarded, the next one commits.
    handle.interrupt();
    let committed = store.attempt_interruptible(&interruption, |w| w.insert_operation(&operation(1)));
    assert!(matches!(committed, Attempted::Committed(())), "{committed:?}");

    // Requested after a commit: it stays committed.
    let committed = store.attempt_interruptible(&interruption, |w| w.insert_operation(&operation(2)));
    interruption.request();
    handle.interrupt();
    assert!(matches!(committed, Attempted::Committed(())), "{committed:?}");
    assert!(store.operation(&id(2)).unwrap().is_some());

    // A replaced connection: the old handle reaches nothing.
    store.close().unwrap();
    handle.interrupt();
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    interruption.set(false);
    let committed = store.attempt_interruptible(&interruption, |w| w.insert_operation(&operation(3)));
    assert!(matches!(committed, Attempted::Committed(())), "{committed:?}");
}

/// The standings as the whole-history representation read them before
/// D2-HIST02: every round's standing, read from every receipt and refusal.
/// Kept only as the reference the bounded `Standings` is checked against.
mod whole_history {
    use rusqlite::{Connection, OptionalExtension};

    use crate::persistence::generated::Authority;
    use crate::persistence::records::{OperationId, Phase};
    use crate::persistence::registration::{CLOSED_PERMIT, RoundStanding};

    #[derive(Clone, Debug)]
    pub struct Standings {
        pub current: u32,
        rounds: Vec<RoundStanding>,
        whole: Option<RoundStanding>,
    }

    impl Standings {
        pub fn of(&self, round: u32) -> RoundStanding {
            if let Some(whole) = &self.whole {
                return whole.clone();
            }
            match round.checked_sub(1).and_then(|index| self.rounds.get(index as usize)) {
                Some(standing) => standing.clone(),
                None => RoundStanding::Unauthorized {
                    authority: Authority::Operation,
                    reason: format!("round {round} is not a round of the operation"),
                },
            }
        }

        pub fn authority(&self, round: u32) -> RoundStanding {
            match self.contradiction() {
                Some(why) => RoundStanding::Contradicted(why.to_owned()),
                None => self.of(round),
            }
        }

        pub fn with_current(mut self, current: RoundStanding) -> Standings {
            if self.whole.is_some() {
                return self;
            }
            match current {
                RoundStanding::Contradicted(_) | RoundStanding::Unauthorized { .. } => self.whole = Some(current),
                current => {
                    if let Some(slot) = self
                        .current
                        .checked_sub(1)
                        .and_then(|index| self.rounds.get_mut(index as usize))
                        .filter(|slot| !matches!(slot, RoundStanding::Contradicted(_)))
                    {
                        *slot = current;
                    }
                }
            }
            self
        }

        pub fn restricted_by(mut self, round: u32, session: RoundStanding) -> Standings {
            if self.whole.is_some() {
                return self;
            }
            match session {
                RoundStanding::Contradicted(_) | RoundStanding::Unauthorized { .. } => self.whole = Some(session),
                RoundStanding::Committed => {}
                session => {
                    let Some(slot) = round.checked_sub(1).and_then(|index| self.rounds.get_mut(index as usize)) else {
                        return self;
                    };
                    match (&*slot, &session) {
                        (RoundStanding::Contradicted(_), _) | (RoundStanding::Committed, RoundStanding::Uncertain) => {}
                        (RoundStanding::Committed, session) => {
                            *slot = RoundStanding::Contradicted(format!(
                                "round {round} is committed in the records, yet this session's registration established {session:?}"
                            ));
                        }
                        (RoundStanding::Registering | RoundStanding::Unconfirmed, RoundStanding::Uncertain) => {
                            *slot = RoundStanding::Uncertain;
                        }
                        _ => {}
                    }
                }
            }
            self
        }

        pub fn unauthorized(&self) -> Option<&str> {
            match &self.whole {
                Some(RoundStanding::Unauthorized { reason, .. }) => Some(reason.as_str()),
                _ => None,
            }
        }

        pub fn contradiction(&self) -> Option<&str> {
            self.whole.iter().chain(&self.rounds).find_map(|standing| match standing {
                RoundStanding::Contradicted(why) => Some(why.as_str()),
                _ => None,
            })
        }
    }

    fn evidence(conn: &Connection, table: &str, id: &OperationId) -> Vec<(u32, String)> {
        let mut statement = conn
            .prepare(&format!(
                "SELECT registration_round, permit_token FROM {table} WHERE operation_id = ?1 ORDER BY registration_round"
            ))
            .unwrap();
        statement
            .query_map([id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    pub fn standings(conn: &Connection, generation: &str, id: &OperationId) -> Standings {
        let whole = |standing: RoundStanding| Standings {
            current: 0,
            rounds: Vec::new(),
            whole: Some(standing),
        };
        let unauthorized = |why: &str| {
            whole(RoundStanding::Unauthorized {
                authority: Authority::Operation,
                reason: format!("{}: {why}", id.as_str()),
            })
        };
        let record: Option<(String, String, String, u32, Option<String>)> = conn
            .query_row(
                "SELECT generation, origin, phase, registration_round, permit_token
                 FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()
            .unwrap();
        let Some((owner, origin, phase, current, permit)) = record else {
            return unauthorized("the operation does not exist");
        };
        if owner != generation {
            return unauthorized("the operation belongs to another database generation");
        }
        if origin != "native" {
            return unauthorized("an adopted legacy record has no native registration");
        }
        let items: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM native_operation_items WHERE operation_id = ?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        if i64::from(current) > items {
            return Standings {
                current,
                rounds: Vec::new(),
                whole: Some(RoundStanding::Contradicted(format!(
                    "{}: round {current} was issued, yet the operation records {items} items",
                    id.as_str()
                ))),
            };
        }
        let receipts = evidence(conn, "native_registration_receipts", id);
        let refusals = evidence(conn, "native_registration_refusals", id);
        if let Some((round, _)) = receipts.iter().chain(&refusals).find(|(round, _)| *round == 0 || *round > current) {
            return Standings {
                current,
                rounds: Vec::new(),
                whole: Some(RoundStanding::Contradicted(format!(
                    "{}: round {round} has a receipt or a refusal, yet it was never issued",
                    id.as_str()
                ))),
            };
        }
        let find = |list: &[(u32, String)], round: u32| {
            list.binary_search_by_key(&round, |(round, _)| *round)
                .ok()
                .map(|index| list[index].1.clone())
        };
        let mut rounds = Vec::with_capacity(current as usize);
        for round in 1..=current {
            let contradicted = |why: &str| RoundStanding::Contradicted(format!("{}: round {round} {why}", id.as_str()));
            let (receipt, refusal) = (find(&receipts, round), find(&refusals, round));
            let standing = if round < current {
                match (receipt, refusal) {
                    (Some(_), None) => RoundStanding::Committed,
                    (Some(_), Some(_)) => contradicted("has both a receipt and a recorded refusal"),
                    (None, _) => contradicted("has no receipt, yet a later round was issued"),
                }
            } else {
                match (permit.as_deref(), receipt, refusal) {
                    (Some(CLOSED_PERMIT), None, None) => RoundStanding::Closed,
                    (Some(CLOSED_PERMIT), ..) => contradicted("is closed, yet has a receipt or a recorded refusal"),
                    (None, ..) => contradicted("has no permit"),
                    (Some(_), Some(_), Some(_)) => contradicted("has both a receipt and a recorded refusal"),
                    (Some(permit), Some(receipt), None) if receipt == permit => RoundStanding::Committed,
                    (Some(_), Some(_), None) => contradicted("is committed under another permit"),
                    (Some(permit), None, Some(refused)) if refused != permit => {
                        contradicted("was refused under another permit")
                    }
                    (Some(_), None, Some(_)) if phase == Phase::Attention.as_str() => RoundStanding::Refused,
                    (Some(_), None, Some(_)) => contradicted(&format!("was refused, yet its operation is {phase}")),
                    (Some(_), None, None) if phase == Phase::Registering.as_str() => RoundStanding::Registering,
                    (Some(_), None, None) if phase == Phase::Attention.as_str() => RoundStanding::Unconfirmed,
                    (Some(_), None, None) => contradicted(&format!("has no receipt, yet its operation is {phase}")),
                }
            };
            rounds.push(standing);
        }
        Standings {
            current,
            rounds,
            whole: None,
        }
    }
}

/// An operation identifier for the `n`th fixture of a test.
fn fixture_id(n: u32) -> OperationId {
    OperationId::parse(&format!("{:032x}", 0x00c2_a000_0000_u64 + u64::from(n))).unwrap()
}

/// Creates operation `op` with `items` items in `phase` at `round` under
/// `permit`, as statements set the records, without receipts or refusals.
fn standing_fixture(store: &mut Store, op: &OperationId, items: u32, phase: &str, round: u32, permit: Option<&str>) {
    store
        .write(|w| {
            w.insert_operation(&NewOperation {
                id: op.clone(),
                ..operation(1)
            })?;
            for ordinal in 0..items {
                w.insert_item(op, &item(ordinal, Effect::Publish, &format!("Final/{ordinal}.cbz"), None))?;
            }
            Ok(())
        })
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE native_operations SET phase = ?2, registration_round = ?3, permit_token = ?4 WHERE operation_id = ?1",
            rusqlite::params![op.as_str(), phase, round, permit],
        )
        .unwrap();
}

/// Records a receipt (`table` the receipts) or a refusal of `round`.
fn standing_evidence(store: &Store, table: &str, op: &OperationId, round: u32, permit: &str) {
    let sql = if table == "receipts" {
        "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
         VALUES (?1, ?2, ?3, '{}', 1)"
    } else {
        "INSERT INTO native_registration_refusals (operation_id, registration_round, permit_token, reason, refused_at)
         VALUES (?1, ?2, ?3, 'refused', 0)"
    };
    store.conn.execute(sql, rusqlite::params![op.as_str(), round, permit]).unwrap();
}

/// D2-HIST02: the bounded standings establish exactly what the
/// whole-history standings established, for every round and every
/// consumer reading (`authority`, `committed`, `contradiction`,
/// `unauthorized`, the current round's `of`), read as they are and
/// combined with every session result (`with_current`, `restricted_by`),
/// across generated records: committed earlier rounds, a current round
/// committed, refused, unconfirmed, registering, closed or contradicted in
/// each way, earlier rounds without receipts or with refusals, evidence of
/// rounds never issued, a current round beyond the item count, and
/// operations with no round, of another generation or adopted from legacy.
/// The one difference is `of` an earlier round after the first contradicted
/// one, whose own evidence is no longer kept: it is that first
/// contradiction, which withholds it in both.
#[test]
fn bounded_standings_establish_what_the_whole_history_established() {
    use super::registration::{CLOSED_PERMIT, RoundStanding};
    use crate::persistence::generated::Authority;

    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let (mine, other) = ("ab".repeat(16), "cd".repeat(16));
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    let sessions = [
        RoundStanding::Committed,
        RoundStanding::Refused,
        RoundStanding::Unconfirmed,
        RoundStanding::Registering,
        RoundStanding::Closed,
        RoundStanding::Uncertain,
        RoundStanding::Contradicted("met by the registration".to_owned()),
        RoundStanding::Unauthorized {
            authority: Authority::Generation,
            reason: "retired".to_owned(),
        },
    ];
    let (mut compared, mut later_withheld) = (0, 0);
    for n in 0..700u32 {
        let op = fixture_id(n);
        let round = next(5) as u32;
        let phase = match (round, next(4)) {
            (0, 0) => "preparing",
            (0, _) => "executing",
            (_, 0) => "registering",
            (_, 1) => "attention",
            (_, 2) => "cleanup",
            _ => "executing",
        };
        let permit = match (round, next(5)) {
            (0, _) => None,
            (_, 0) if phase != "registering" => Some(CLOSED_PERMIT),
            _ => Some(mine.as_str()),
        };
        let items = match next(8) {
            0 => round.saturating_sub(1),
            1 => round + 2,
            _ => round,
        };
        standing_fixture(&mut store, &op, items, phase, round, permit);
        for r in 1..=round + 1 {
            let (receipt, refusal) = match r.cmp(&round) {
                std::cmp::Ordering::Less => (next(8) != 0, next(8) == 0),
                std::cmp::Ordering::Equal => (next(5) < 2, next(4) == 0),
                std::cmp::Ordering::Greater => (next(12) == 0, next(16) == 0),
            };
            let permit_of = |pick: u64| if pick == 0 { other.as_str() } else { mine.as_str() };
            if receipt {
                standing_evidence(&store, "receipts", &op, r, permit_of(next(6)));
            }
            if refusal {
                standing_evidence(&store, "refusals", &op, r, permit_of(next(6)));
            }
        }
        match next(40) {
            0 => {
                store
                    .conn
                    .execute("UPDATE native_operations SET generation = ?2 WHERE operation_id = ?1", [op.as_str(), &other])
                    .unwrap();
            }
            1 if round == 0 => {
                store
                    .conn
                    .execute(
                        "UPDATE native_operations SET origin = 'legacy', legacy = '{}' WHERE operation_id = ?1",
                        [op.as_str()],
                    )
                    .unwrap();
            }
            _ => {}
        }

        let new = store.standings(&op).unwrap();
        assert_eq!(store.write(|w| w.standings(&op)).unwrap(), new, "read within a write and outside one");
        let old = whole_history::standings(&store.conn, GENERATION, &op);
        let first_withheld = (1..old.current).find(|r| matches!(old.of(*r), RoundStanding::Contradicted(_)));
        let same = |new: &super::registration::Standings, old: &whole_history::Standings, what: &str| {
            let first_withheld = (1..old.current).find(|r| matches!(old.of(*r), RoundStanding::Contradicted(_)));
            assert_eq!(new.current, old.current, "{n} {what}");
            assert_eq!(new.contradiction(), old.contradiction(), "{n} {what}: {new:?} {old:?}");
            assert_eq!(new.unauthorized(), old.unauthorized(), "{n} {what}");
            for r in 0..=old.current + 1 {
                assert_eq!(new.authority(r), old.authority(r), "{n} {what} round {r}: {new:?} {old:?}");
                assert_eq!(new.committed(r), old.authority(r).committed(), "{n} {what} round {r}");
                match first_withheld {
                    Some(first) if r > first && r < old.current && new.unauthorized().is_none() => {
                        assert_eq!(new.of(r), RoundStanding::Contradicted(new.contradiction().unwrap().to_owned()));
                    }
                    _ => assert_eq!(new.of(r), old.of(r), "{n} {what} of round {r}: {new:?} {old:?}"),
                }
            }
        };
        same(&new, &old, "read");
        for session in &sessions {
            same(&new.clone().with_current(session.clone()), &old.clone().with_current(session.clone()), "with_current");
            for r in 0..=round + 1 {
                let (new, old) = (new.clone().restricted_by(r, session.clone()), old.clone().restricted_by(r, session.clone()));
                same(&new, &old, &format!("restricted_by({r}, {session:?})"));
            }
        }
        compared += 1;
        later_withheld += usize::from(first_withheld.is_some_and(|first| first + 1 < old.current));
    }
    assert_eq!(compared, 700);
    assert!(later_withheld > 0, "the fixtures include rounds after a first contradiction");
}

/// D2-HIST02: what reading the standings and establishing a round hold of
/// an operation does not grow with its members or rounds. Read from actual
/// records, an operation of 2 400 single-member rounds and one of 3 hold
/// standings of the same bounded texts, and their recovered entries claim
/// the same execution structure; the round check reads the records without
/// keeping their ordinals and still refuses more members or retained
/// captures than were counted, while every earlier round's standing stays
/// what its receipt establishes.
#[test]
fn standings_and_the_round_check_stay_bounded_across_rounds() {
    use super::registration::RoundStanding;
    use crate::jobs::Resource;

    let scratch = Scratch::new();
    let path = database(&scratch, "app.db", Some(schema::EFFECTS_SQL));
    let mut store = Store::open_expecting(&path, GENERATION).unwrap();
    let permit = "ab".repeat(16);
    let mut entries = Vec::new();
    for (n, rounds) in [(1u32, 3u32), (2, 2_400)] {
        let op = fixture_id(n);
        standing_fixture(&mut store, &op, rounds, "registering", rounds, Some(&permit));
        store
            .conn
            .execute(
                "UPDATE native_operation_items SET registered_round = ordinal + 1, state = 'applied', pending = 1
                 WHERE operation_id = ?1",
                [op.as_str()],
            )
            .unwrap();
        for round in 1..rounds {
            standing_evidence(&store, "receipts", &op, round, &"cd".repeat(16));
        }
        let standings = store.standings(&op).unwrap();
        assert_eq!((standings.current, standings.of(rounds)), (rounds, RoundStanding::Registering));
        assert!((1..rounds).all(|round| standings.committed(round)), "{rounds} rounds");
        assert_eq!(standings.heap_bytes(), 0, "no contradiction, no text");

        store
            .conn
            .execute(
                "DELETE FROM native_registration_receipts WHERE operation_id = ?1 AND registration_round = 2",
                [op.as_str()],
            )
            .unwrap();
        let withheld = store.standings(&op).unwrap();
        assert!(withheld.contradiction().is_some_and(|why| why.contains("round 2 has no receipt")));
        assert!(!withheld.committed(1) && withheld.heap_bytes() <= 256 + crate::specification::ALLOCATION_OVERHEAD);
        standing_evidence(&store, "receipts", &op, 2, &"cd".repeat(16));

        let extent = store.extent(&op).unwrap().unwrap();
        assert_eq!((extent.round, extent.members, extent.retained), (rounds, 1, 0));
        store.write(|w| w.check_round(&op, rounds, 1, 0)).unwrap();
        assert!(matches!(store.write(|w| w.check_round(&op, rounds, 0, 0)), Err(PersistenceError::Conflict(_))));
        let structure = crate::generated::registration::needs()
            .into_iter()
            .find_map(|(resource, need)| (resource == Resource::Structures).then_some(need.bytes));
        entries.push((structure, std::mem::size_of_val(&standings)));
    }
    assert_eq!(entries[0], entries[1], "the same claim and representation for 3 and 2 400 rounds");
    assert_eq!(entries[0].0, Some(crate::generated::registration::RECOVERED_STRUCTURE_BYTES));
}
