//! Native Restore and adoption: the operations end to end on a real
//! application database created by the native initializer from the
//! repository's migrations, the session's engine with its write owner, and
//! the session's read service; and the pure parts (requests, material,
//! workspace scenarios, the release-notification transformation).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, params};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::transform::notifications;
use super::transform::workspace::{self, Binding, Incompatible};
use super::*;
use crate::allocations::measure_charged;
use crate::archive::tests::{gated_engine, waiting_token};
use crate::backup::{Backing, GRANT, Managed};
use crate::category::tests::{connection, terminal};
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::resources::Capacities;
use crate::jobs::{BackgroundRefused, Declared, Exclusion, JobState, Ledger, Snapshot, Work};
use crate::persistence::identity::IDENTITY_KEY;
use crate::persistence::initialize::{self, Creation, Installation};
use crate::persistence::legacy::SOURCES_KEY;

const CURRENT: &str = "00112233445566778899aabbccddeeff";
const OTHER: &str = "ffeeddccbbaa99887766554433221100";
const WAIT: Duration = Duration::from_secs(30);
const LEDGER: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (filename TEXT PRIMARY KEY, applied_at TEXT NOT NULL);";

fn migrations() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations")
}

fn migration_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(migrations())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| file.extension().is_some_and(|extension| extension == "sql"))
        .collect();
    files.sort();
    files
}

/// A live installation: the application database created by the native
/// initializer (every migration, WAL), carrying the logical identity
/// `CURRENT`, bound to its reserved workspace under `<scratch>/projects`,
/// with the session's engine (and write owner) and read service attached to
/// its Restore authority.
struct Fixture {
    scratch: Scratch,
    database: PathBuf,
    generation: String,
    composition: Arc<Composition>,
    authority: Arc<Authority>,
    engine: Arc<Engine>,
    reads: Arc<Reads>,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with_frontend(None)
    }

    fn with_frontend(frontend: Option<libc::pid_t>) -> Fixture {
        Fixture::assemble(frontend, gated_engine())
    }

    /// The installation with a session engine of the approved production
    /// configuration (`Limits::production()`: four execution slots, three
    /// staged validation units, the production `Structures` capacity).
    fn production() -> Fixture {
        Fixture::assemble(None, Arc::new(Engine::new(crate::jobs::Limits::production()).unwrap()))
    }

    /// The installation with a composition that takes over legacy records.
    fn adopting() -> Fixture {
        Fixture::composed(None, gated_engine(), LegacyAdoption::Active)
    }

    fn assemble(frontend: Option<libc::pid_t>, engine: Arc<Engine>) -> Fixture {
        Fixture::composed(frontend, engine, LegacyAdoption::default())
    }

    fn composed(frontend: Option<libc::pid_t>, engine: Arc<Engine>, legacy: LegacyAdoption) -> Fixture {
        let scratch = Scratch::new();
        let projects = scratch.subdir("projects");
        let database = scratch.path.join("app.db");
        let generation = initialize::initialize(&database, &migrations(), Creation::Authorized, Installation::Authorized).unwrap().generation;
        connection(&database).execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", params![IDENTITY_KEY, CURRENT]).unwrap();
        let mut store = Store::open_expecting(&database, &generation).unwrap();
        let composition = Composition::open_production(&mut store, &database, &projects).unwrap();
        store.close().unwrap();
        let authority = Arc::new(Authority::new(&database, Some(&migrations())));
        let composition =
            Arc::new(composition.with_backups(Managed::new(&scratch.path, &database, 20)).with_restoration(Arc::clone(&authority)).with_legacy_adoption(legacy));
        engine.start_writer(&database, &generation).unwrap();
        let ledger = Arc::new(Ledger::new(Capacities::provisional(100, 60_000, 1700, 1, 0), || {}));
        let reads = Arc::new(Reads::start(&database, &generation, ledger).unwrap());
        authority.attach_engine(&engine);
        authority.attach_reads(Arc::clone(&reads));
        if let Some(group) = frontend {
            authority.attach_frontend(group);
        }
        Fixture { scratch, database, generation, composition, authority, engine, reads }
    }

    fn backups(&self) -> PathBuf {
        self.scratch.path.join(crate::backup::DIRECTORY)
    }

    /// The Restore directories beside the database.
    fn restore_directories(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.scratch.path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with(DIRECTORY_PREFIX))
            .collect()
    }

    /// A Backup published by the accepted Backup job; its name.
    fn backup(&self) -> String {
        let created = run(self, json!({ "operation": "create" }));
        assert_eq!(created["outcome"], "published", "{created}");
        created["filename"].as_str().unwrap().to_owned()
    }

    /// A managed Backup `name` copied from the live database and altered by
    /// `alter`.
    fn derived(&self, name: &str, alter: impl FnOnce(&Connection)) -> String {
        fs::create_dir_all(self.backups()).unwrap();
        let path = self.backups().join(name);
        connection(&self.database).execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        let conn = connection(&path);
        alter(&conn);
        conn.close().unwrap();
        name.to_owned()
    }

    /// A supported historical Backup `name`: the first `count` migrations,
    /// as the application of that time applied them, and no identity,
    /// generation or workspace token.
    fn historical(&self, name: &str, count: usize) -> String {
        fs::create_dir_all(self.backups()).unwrap();
        let conn = Connection::open(self.backups().join(name)).unwrap();
        conn.execute_batch(LEDGER).unwrap();
        for file in migration_files().into_iter().take(count) {
            let sql = fs::read_to_string(&file).unwrap();
            conn.execute_batch(&format!("BEGIN; {sql}\nCOMMIT;")).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            let filename = file.file_name().unwrap().to_str().unwrap().to_owned();
            conn.execute("INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, datetime('now'))", [filename]).unwrap();
        }
        conn.close().unwrap();
        name.to_owned()
    }

    /// The read service's answer for the generation its connection holds.
    fn served_generation(&self) -> Result<String, crate::reads::Refused> {
        let read: crate::reads::Read = Box::new(|store: &Store| Ok(json!({ "generation": store.generation() })));
        let id = self.reads.submit("read_failed", read)?;
        let deadline = Instant::now() + WAIT;
        loop {
            match self.reads.query(id).unwrap() {
                crate::reads::View::Pending => {
                    assert!(Instant::now() < deadline, "read {id} never completed");
                    std::thread::sleep(Duration::from_millis(1));
                }
                crate::reads::View::Completed(value) => {
                    self.reads.release(id).unwrap();
                    return Ok(value["generation"].as_str().unwrap().to_owned());
                }
                crate::reads::View::Failed(code, message) => panic!("read failed: {code} {message}"),
            }
        }
    }

    /// Retires the session and confirms that everything closed cleanly.
    fn finish(self) {
        self.engine.retire();
        assert!(self.engine.join().settled());
        self.reads.retire();
        assert!(self.reads.join_by(Instant::now() + WAIT) && self.reads.closed_cleanly());
    }
}

/// A Backup job admitted and selected, waiting at its gate: its number and
/// gate token.
fn gated(fx: &Fixture) -> (u64, String) {
    let work = Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned())));
    let id = fx.engine.submit_gated(fx.engine_submission(), GRANT, work).unwrap().id;
    (id, waiting_token(&fx.engine, id))
}

/// Delivers `specification` to gated job `id` and authorizes it.
fn deliver(fx: &Fixture, id: u64, token: &str, specification: Value) -> u64 {
    let bytes = specification.to_string().into_bytes();
    let declared = Declared { bytes: bytes.len(), paths: 0 };
    fx.engine.proceed(id, token, Some(declared), 0, &bytes, true).unwrap();
    id
}

fn submit(fx: &Fixture, specification: Value) -> u64 {
    let (id, token) = gated(fx);
    deliver(fx, id, &token, specification)
}

impl Fixture {
    /// A fresh submission number.
    fn engine_submission(&self) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

fn outcome(snapshot: &Snapshot) -> Value {
    let retained = snapshot.result.as_ref().unwrap_or_else(|| panic!("no retained outcome: {:?}", snapshot.state));
    summary(retained).or_else(|| crate::backup::summary(retained)).expect("a Backup job outcome")[crate::backup::KIND].clone()
}

fn run(fx: &Fixture, specification: Value) -> Value {
    outcome(&terminal(&fx.engine, submit(fx, specification)))
}

fn prepare(fx: &Fixture, filename: &str) -> Value {
    run(fx, json!({ "operation": "restore_prepare", "filename": filename }))
}

fn install(fx: &Fixture, token: &str) -> Value {
    run(fx, json!({ "operation": "restore_install", "token": token }))
}

/// Settles as the client that adopted the generation the composition serves.
fn settle(fx: &Fixture, token: &str) -> Value {
    run(fx, json!({ "operation": "restore_settle", "token": token, "generation": fx.composition.generation() }))
}

fn discard(fx: &Fixture, token: &str) -> Value {
    run(fx, json!({ "operation": "restore_discard", "token": token }))
}

/// Discards the preparation an observation reported as `reference`.
fn discard_observed(fx: &Fixture, reference: &str) -> Value {
    run(fx, json!({ "operation": "restore_discard", "reference": reference }))
}

fn observe(fx: &Fixture) -> Value {
    run(fx, json!({ "operation": "restore_observe" }))
}

/// The recovery reference of the reversible preparation held now.
fn observed_reference(fx: &Fixture) -> String {
    let observed = observe(fx);
    assert_eq!((observed["outcome"].as_str(), observed["held"].as_str()), (Some("observed"), Some("prepared")), "{observed}");
    assert!(observed["token"].is_null(), "an observation never reports a token: {observed}");
    observed["reference"].as_str().unwrap().to_owned()
}

/// Prepares, installs and settles `filename`.
fn restore(fx: &Fixture, filename: &str) -> [Value; 3] {
    let prepared = prepare(fx, filename);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let token = prepared["token"].as_str().unwrap().to_owned();
    let installed = install(fx, &token);
    let settled = settle(fx, &token);
    [prepared, installed, settled]
}

fn read_only(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).unwrap()
}

fn meta(path: &Path, key: &str) -> Option<String> {
    let conn = read_only(path);
    let value = conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| row.get(0)).optional().unwrap();
    conn.close().unwrap();
    value
}

fn scalar(path: &Path, sql: &str) -> i64 {
    let conn = read_only(path);
    let value = conn.query_row(sql, [], |row| row.get(0)).unwrap();
    conn.close().unwrap();
    value
}

fn digest(path: &Path) -> String {
    hex(&Sha256::digest(fs::read(path).unwrap()))
}

/// The enabled release notification settings `seed` stores.
fn seed_settings() -> Value {
    let at = "2026-01-01T00:00:00.000Z";
    json!({
        "version": 1, "enabled": true, "enabledChannels": ["ntfy"], "emailRecipient": null, "dateOnlyTime": "09:00",
        "advance": { "enabled": false, "leadMinutes": 1440 }, "scheduled": { "enabled": true },
        "overdue": { "enabled": true, "graceMinutes": 60 }, "overdueRepeat": { "enabled": false, "intervalMinutes": 1440 },
        "activation": { "activatedAt": at, "channels": {
            "email": { "generation": 0, "activatedAt": null }, "ntfy": { "generation": 1, "activatedAt": at },
            "gotify": { "generation": 0, "activatedAt": null }, "webhook": { "generation": 0, "activatedAt": null } } }
    })
}

/// Content the four Restore transactions change: enabled release
/// notifications with unsent deliveries of four standings, a note deletion
/// snapshot, and a project (7) whose release schedules them.
fn seed(database: &Path) {
    let conn = connection(database);
    let at = "2026-01-01T00:00:00.000Z";
    let settings = seed_settings();
    conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", params![notifications::SETTINGS_KEY, settings.to_string()]).unwrap();
    conn.execute(
        "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (7, 'p', '7-p', 'tbd', 'images', '7-p')",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO releases (id, project_id, title, planned_date) VALUES (1, 7, 'moved', '2027-01-01');
         INSERT INTO releases (id, project_id, title, planned_date) VALUES (2, 7, 'kept', '2027-01-01');
         INSERT INTO releases (id, project_id, title, planned_date, published_date) VALUES (3, 7, 'out', '2027-01-01', '2026-12-01');",
    )
    .unwrap();
    let current = notifications::fingerprint(Some("2027-01-01"), None, "09:00", &notifications::zone_name()).unwrap();
    for (event, release, fingerprint) in [("e1", 1, "a".repeat(64)), ("e2", 2, current.clone()), ("e3", 3, current)] {
        conn.execute(
            "INSERT INTO release_notification_occurrences (event_id, release_id, occurrence_key, reason, schedule_fingerprint, due_at, payload_json, created_at)
             VALUES (?1, ?2, ?1, 'release.scheduled', ?3, ?4, '{}', ?4)",
            params![event, release, fingerprint, at],
        )
        .unwrap();
    }
    for (delivery, event, channel) in [("d1", "e1", "ntfy"), ("d2", "e1", "email"), ("d3", "e2", "email"), ("d4", "e3", "email")] {
        conn.execute(
            "INSERT INTO release_notification_deliveries
                 (delivery_id, event_id, channel, destination_identity, activation_generation, state, next_attempt_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, 'pending', ?5, ?5, ?5)",
            params![delivery, event, channel, "b".repeat(64), at],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO note_deletion_snapshots (id, owner_key, note_id, book_id, created_at, expires_at, snapshot_version, snapshot_json)
         VALUES (?1, ?2, 1, 1, 1, 2, 1, '{}')",
        params!["c".repeat(64), "d".repeat(64)],
    )
    .unwrap();
}

/// Each delivery's state and failure code.
fn deliveries(database: &Path) -> BTreeMap<String, (String, Option<String>)> {
    let conn = read_only(database);
    let mut statement = conn.prepare("SELECT delivery_id, state, failure_code FROM release_notification_deliveries").unwrap();
    let rows = statement.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))).unwrap().collect::<Result<_, _>>().unwrap();
    drop(statement);
    conn.close().unwrap();
    rows
}

fn generation_of(value: &Value) -> String {
    value["generation"].as_str().unwrap_or_else(|| panic!("no generation: {value}")).to_owned()
}

// ---- Pure parts ----

#[test]
fn restore_operations_are_recognized_and_validated() {
    let parse = |value: Value| Request::parse(value.to_string().as_bytes());
    assert_eq!(
        parse(json!({ "operation": "restore_prepare", "filename": "a" })),
        Some(Ok(Request::Prepare { filename: "a".into(), time_zone: None }))
    );
    assert_eq!(
        parse(json!({ "operation": "restore_prepare", "filename": "a", "time_zone": "Europe/Berlin" })),
        Some(Ok(Request::Prepare { filename: "a".into(), time_zone: Some("Europe/Berlin".into()) }))
    );
    assert!(matches!(parse(json!({ "operation": "restore_prepare", "filename": "a", "time_zone": "" })), Some(Err(_))));
    assert!(matches!(parse(json!({ "operation": "restore_prepare", "filename": "a", "time_zone": "x".repeat(129) })), Some(Err(_))));
    assert_eq!(parse(json!({ "operation": "restore_install", "token": "t" })), Some(Ok(Request::Install { token: "t".into() })));
    assert_eq!(
        parse(json!({ "operation": "restore_settle", "token": "t", "generation": "g" })),
        Some(Ok(Request::Settle { token: "t".into(), generation: Some("g".into()) }))
    );
    assert_eq!(parse(json!({ "operation": "restore_settle", "token": "t" })), Some(Ok(Request::Settle { token: "t".into(), generation: None })));
    assert_eq!(parse(json!({ "operation": "restore_discard", "token": "t" })), Some(Ok(Request::Discard { target: Target::Token("t".into()) })));
    let reference = "00112233445566778899aabbccddeeff";
    assert_eq!(
        parse(json!({ "operation": "restore_discard", "reference": reference, "token": null })),
        Some(Ok(Request::Discard { target: Target::Reference(parse_reference(reference).unwrap()) }))
    );
    // C1-R1-F01: a discard names exactly one preparation; never whatever is
    // held.
    for unnamed in [
        json!({ "operation": "restore_discard" }),
        json!({ "operation": "restore_discard", "token": null }),
        json!({ "operation": "restore_discard", "token": null, "reference": null }),
        json!({ "operation": "restore_discard", "token": "t", "reference": reference }),
        json!({ "operation": "restore_discard", "reference": "not-a-reference" }),
        json!({ "operation": "restore_discard", "reference": reference.to_uppercase() }),
        json!({ "operation": "restore_discard", "reference": &reference[1..] }),
        json!({ "operation": "restore_discard", "reference": 4 }),
    ] {
        assert!(matches!(parse(unnamed.clone()), Some(Err(_))), "{unnamed}");
    }
    assert_eq!(parse(json!({ "operation": "restore_observe" })), Some(Ok(Request::Observe)));
    assert!(matches!(parse(json!({ "operation": "restore_prepare" })), Some(Err(_))));
    assert!(matches!(parse(json!({ "operation": "restore_install", "token": 4 })), Some(Err(_))));
    assert!(matches!(parse(json!({ "operation": "restore_discard", "token": 4 })), Some(Err(_))));
    // A reference is a one-way digest of its token: distinct for distinct
    // tokens, never the token itself.
    let (a, b) = ("a".repeat(32), "b".repeat(32));
    assert_ne!(reference_of(a.as_bytes()), reference_of(b.as_bytes()));
    assert_ne!(hex(&reference_of(a.as_bytes())), a);
    assert_eq!(parse_reference(&hex(&reference_of(a.as_bytes()))), Some(reference_of(a.as_bytes())));
    // Everything else is the Backup job's own to validate.
    assert_eq!(parse(json!({ "operation": "create" })), None);
    assert_eq!(parse(json!({ "operation": "delete", "filename": "a" })), None);
    assert_eq!(Request::parse(b"not json"), None);
    assert_eq!(parse(json!(["restore_prepare"])), None);
}

#[test]
fn startup_examination_distinguishes_unsettled_material_from_residue() {
    let scratch = Scratch::new();
    let database = scratch.path.join("app.db");
    fs::write(&database, b"db").unwrap();
    assert_eq!(examine_material(&database).unwrap(), (Vec::new(), Vec::new()));
    let stage_only = scratch.subdir(&format!("{DIRECTORY_PREFIX}0001"));
    fs::write(stage_only.join(STAGE), b"s").unwrap();
    let (unsettled, residue) = examine_material(&database).unwrap();
    assert!(unsettled.is_empty());
    assert_eq!(residue, vec![stage_only.clone()]);
    let retained = scratch.subdir(&format!("{DIRECTORY_PREFIX}0002"));
    fs::write(retained.join(ORIGINAL), b"o").unwrap();
    let (unsettled, _) = examine_material(&database).unwrap();
    assert_eq!(unsettled, vec![Material { directory: retained.clone(), original: true, candidate: false, database_present: true }]);
    assert!(material_refusal(&unsettled[0]).contains("not confirmed adopted"));
    fs::remove_file(&database).unwrap();
    let (unsettled, _) = examine_material(&database).unwrap();
    assert!(material_refusal(&unsettled[0]).contains("the replacement not installed"));
    fs::write(&database, b"db").unwrap();
    fs::write(retained.join(CANDIDATE), b"c").unwrap();
    let (unsettled, _) = examine_material(&database).unwrap();
    assert!(material_refusal(&unsettled[0]).contains("uncertain"));
    // Nothing was opened, moved or removed.
    assert!(stage_only.join(STAGE).exists() && retained.join(ORIGINAL).exists() && retained.join(CANDIDATE).exists());
}

/// The native operation schema of the stage (`main`) and of the live
/// database (`live`), both in memory, through one connection as an
/// installation compares them.
fn records_pair() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("ATTACH DATABASE ':memory:' AS live", []).unwrap();
    for schema in ["main", "live"] {
        conn.execute_batch(&format!(
            "CREATE TABLE {schema}.native_operations (operation_id TEXT PRIMARY KEY, generation TEXT, label TEXT, project_id TEXT,
                 root_label TEXT, private_dir TEXT, phase TEXT, registration_round INTEGER, permit_token TEXT, registration_context TEXT,
                 outcome TEXT, acknowledged_at TEXT, created_at TEXT, updated_at TEXT, origin TEXT, legacy INTEGER);
             CREATE TABLE {schema}.native_operation_items (operation_id TEXT, ordinal INTEGER, effect TEXT, path TEXT, source_path TEXT,
                 state TEXT, stage_name TEXT, stage_length INTEGER, retained_slot TEXT, retained_kind TEXT, pending INTEGER,
                 registered_round INTEGER, detail TEXT, registration_context TEXT, legacy INTEGER);"
        ))
        .unwrap();
    }
    conn
}

/// Records operation `id` in `schema` in `phase`, its private directory
/// `op-<id>` and one item per retention slot.
fn record(conn: &Connection, schema: &str, id: &str, phase: &str, slots: &[&str]) {
    conn.execute(
        &format!("INSERT INTO {schema}.native_operations (operation_id, phase, private_dir, origin) VALUES (?1, ?2, ?3, 'native')"),
        params![id, phase, format!("op-{id}")],
    )
    .unwrap();
    for (ordinal, slot) in slots.iter().enumerate() {
        conn.execute(
            &format!("INSERT INTO {schema}.native_operation_items (operation_id, ordinal, path, retained_slot) VALUES (?1, ?2, 'p', ?3)"),
            params![id, ordinal as i64, slot],
        )
        .unwrap();
    }
}

/// A workspace given by its entries' names, for comparisons decided without
/// a directory.
impl workspace::Entries for BTreeSet<String> {
    fn holds(&self, name: &str) -> std::io::Result<bool> {
        Ok(self.contains(name))
    }

    fn visit(&self, each: &mut dyn FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()> {
        self.iter().try_for_each(|name| each(name))
    }
}

/// L4-DEC-WORKSPACE scenarios decided from the records of both databases,
/// walked in step, and the entries.
#[test]
fn workspace_compatibility_follows_the_approved_scenarios() {
    let entries = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<String>>();
    let compare = |conn: &Connection, entries: Option<&BTreeSet<String>>| workspace::compare(conn, entries.map(|entries| entries as &dyn workspace::Entries)).unwrap();
    // A: neither database holds unsettled work; an empty workspace.
    assert_eq!(compare(&records_pair(), Some(&entries(&[]))), Ok(()));
    // B: the same unsettled operation in both, its workspace entries named.
    let both = records_pair();
    record(&both, "main", "a", "executing", &["slot-1"]);
    record(&both, "live", "a", "executing", &["slot-1"]);
    assert_eq!(compare(&both, Some(&entries(&["op-a", "slot-1"]))), Ok(()));
    // C: a later unsettled operation the stage omits, or holds otherwise
    // (its row, or one of its items).
    let omitted = records_pair();
    record(&omitted, "live", "a", "executing", &["slot-1"]);
    assert_eq!(compare(&omitted, None), Err(Incompatible::Omitted("a".into())));
    let changed = records_pair();
    record(&changed, "live", "a", "executing", &["slot-1"]);
    record(&changed, "main", "a", "registering", &["slot-1"]);
    assert_eq!(compare(&changed, None), Err(Incompatible::Omitted("a".into())));
    let item = records_pair();
    record(&item, "live", "a", "executing", &["slot-1"]);
    record(&item, "main", "a", "executing", &["slot-2"]);
    assert_eq!(compare(&item, None), Err(Incompatible::Omitted("a".into())));
    // D: the stage's unsettled operation is settled in the current database.
    let historical = records_pair();
    record(&historical, "live", "b", "settled", &[]);
    record(&historical, "main", "b", "executing", &[]);
    assert_eq!(compare(&historical, None), Err(Incompatible::Historical("b".into())));
    // C is reported before D, whatever their identifier order.
    let precedence = records_pair();
    record(&precedence, "live", "a", "settled", &[]);
    record(&precedence, "main", "a", "executing", &[]);
    record(&precedence, "live", "z", "executing", &[]);
    assert_eq!(compare(&precedence, None), Err(Incompatible::Omitted("z".into())));
    // J: an earlier unsettled operation unknown to the current database,
    // its retained originals still held.
    let earlier = records_pair();
    record(&earlier, "main", "a", "executing", &["slot-1"]);
    assert_eq!(compare(&earlier, Some(&entries(&["op-a", "slot-1"]))), Ok(()));
    // K: a retained original no longer held.
    assert_eq!(compare(&earlier, Some(&entries(&["op-a"]))), Err(Incompatible::RetainedMissing("a".into())));
    // L: an entry no record of the stage names.
    assert_eq!(compare(&records_pair(), Some(&entries(&["stray"]))), Err(Incompatible::Unknown("stray".into())));
    assert_eq!(compare(&earlier, Some(&entries(&["op-a", "slot-1", "stray"]))), Err(Incompatible::Unknown("stray".into())));
    // A database without the native schema has no records.
    let bare = Connection::open_in_memory().unwrap();
    bare.execute("ATTACH DATABASE ':memory:' AS live", []).unwrap();
    assert_eq!(compare(&bare, Some(&entries(&[]))), Ok(()));
}

/// F, G, H, I: the binding of the stage to the current workspace.
#[test]
fn the_stage_is_bound_only_to_the_current_workspace() {
    let token = "1".repeat(64);
    let stage = |held: Option<&str>, dependent: bool| {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE native_operations (operation_id TEXT, origin TEXT, root_label TEXT);",
        )
        .unwrap();
        if let Some(held) = held {
            conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", params![WORKSPACE_TOKEN_KEY, held]).unwrap();
        }
        if dependent {
            conn.execute("INSERT INTO native_operations VALUES ('x', 'native', 'projects')", []).unwrap();
        }
        conn
    };
    assert_eq!(workspace::bind(&stage(Some(&token), false), &token, "projects"), Ok(Binding::Matching));
    let fresh = stage(None, false);
    assert_eq!(workspace::bind(&fresh, &token, "projects"), Ok(Binding::Transferred));
    let held: String = fresh.query_row("SELECT value FROM app_meta WHERE key = ?1", [WORKSPACE_TOKEN_KEY], |row| row.get(0)).unwrap();
    assert_eq!(held, token);
    assert_eq!(workspace::bind(&stage(None, true), &token, "projects"), Err(Incompatible::PreBindingDependent));
    assert_eq!(workspace::bind(&stage(Some(&"2".repeat(64)), false), &token, "projects"), Err(Incompatible::OtherWorkspace));
    assert!(matches!(workspace::bind(&stage(Some("malformed"), false), &token, "projects"), Err(Incompatible::Ownership(_))));
}

#[test]
fn notification_settings_are_normalized_as_the_application_normalizes_them() {
    let defaults = notifications::normalize(None);
    assert!(!defaults.enabled);
    assert_eq!(notifications::normalize(Some("{ not json")), defaults);
    assert_eq!(notifications::normalize(Some(r#"{"version":2}"#)), defaults);
    // The schedule fingerprint is JSON.stringify's compact form.
    let expected = hex(&Sha256::digest(br#"["schedule.v1","2027-01-01",null,"09:00","UTC"]"#));
    assert_eq!(notifications::fingerprint(Some("2027-01-01"), None, "09:00", "UTC").as_deref(), Some(expected.as_str()));
    assert_eq!(notifications::fingerprint(Some("2027-13-01"), None, "09:00", "UTC"), None);
    assert_eq!(notifications::fingerprint(Some("2027-01-01"), Some("25:00"), "09:00", "UTC"), None);
    assert_eq!(notifications::fingerprint(None, None, "09:00", "UTC"), None);
}

// ---- End to end ----

/// L4-WP4-D01 Option A, case A, with case E: a Backup of the current
/// identity is adopted carrying it, under a creation generation distinct
/// from the Backup's and the replaced database's; the four Restore
/// transactions applied; the selected Backup unchanged; the stale
/// generation refused; and the same Backup restored again under another
/// fresh generation.
#[test]
fn a_backup_of_the_current_identity_is_adopted_under_a_fresh_generation_each_time() {
    let fx = Fixture::new();
    seed(&fx.database);
    let backup = fx.backup();
    let selected = fx.backups().join(&backup);
    let (backup_digest, backup_generation) = (digest(&selected), meta(&selected, GENERATION_KEY).unwrap());
    assert_eq!(backup_generation, fx.generation, "a Backup keeps the generation it was taken under (D11.6)");
    connection(&fx.database)
        .execute("INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (9, 'later', '9-later', 'tbd', 'images', '9-later')", [])
        .unwrap();
    let token_before = meta(&fx.database, WORKSPACE_TOKEN_KEY);

    let [prepared, installed, settled] = restore(&fx, &backup);
    assert_eq!(prepared["identity"], "carried", "{prepared}");
    assert_eq!(prepared["binding"], "matching");
    assert_eq!(prepared["notifications"], json!({ "disabled": true, "cancelled": 4 }));
    assert_eq!(generation_of(&prepared), fx.generation, "preparation changes nothing live");
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(settled["outcome"], "settled", "{settled}");
    let first = generation_of(&installed);
    assert_ne!(first, fx.generation);
    assert_ne!(first, backup_generation);
    assert_eq!(fx.composition.generation(), first);
    assert_eq!(fx.served_generation().unwrap(), first, "the read service serves the adopted database");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);

    // The adopted database: the Backup's content and identity, the fresh
    // generation, the bound token, the Restore transactions.
    assert_eq!(meta(&fx.database, GENERATION_KEY).as_deref(), Some(first.as_str()));
    assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(CURRENT));
    assert_eq!(meta(&fx.database, WORKSPACE_TOKEN_KEY), token_before);
    assert_eq!(scalar(&fx.database, "SELECT COUNT(*) FROM projects WHERE id = 9"), 0);
    assert_eq!(scalar(&fx.database, "SELECT COUNT(*) FROM note_deletion_snapshots"), 0);
    assert!(!notifications::normalize(meta(&fx.database, notifications::SETTINGS_KEY).as_deref()).enabled);
    let reasons: BTreeMap<String, Option<String>> = deliveries(&fx.database).into_iter().map(|(id, (state, code))| {
        assert_eq!(state, "cancelled");
        (id, code)
    }).collect();
    assert_eq!(reasons["d1"].as_deref(), Some("notifications_disabled"), "a deactivated channel's delivery");
    assert_eq!(reasons["d2"].as_deref(), Some("schedule_changed"));
    assert_eq!(reasons["d3"].as_deref(), Some("notifications_disabled"));
    assert_eq!(reasons["d4"].as_deref(), Some("release_published"));
    let lifecycle: Value = serde_json::from_str(&meta(&fx.database, "images.publication_lifecycle.v1").unwrap()).unwrap();
    assert_eq!((lifecycle["mode"].as_str(), lifecycle["repairRequired"].as_bool()), (Some("restore"), Some(true)));

    // The selected Backup is unchanged; no Restore material remains; the
    // replaced database's generation is refused.
    assert_eq!(digest(&selected), backup_digest);
    assert!(fx.restore_directories().is_empty());
    assert!(Store::open_expecting(&fx.database, &fx.generation).is_err(), "the replaced generation is stale");
    assert!(Store::open_expecting(&fx.database, &first).unwrap().close().is_ok());

    // E: the same Backup again.
    let [_, again, _] = restore(&fx, &backup);
    assert_eq!(again["outcome"], "installed", "{again}");
    let second = generation_of(&again);
    assert!(second != first && second != fx.generation && second != backup_generation);
    assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(CURRENT));
    assert!(Store::open_expecting(&fx.database, &first).is_err());
    assert_eq!(fx.served_generation().unwrap(), second);
    assert_eq!(digest(&selected), backup_digest);
    // The adopted session keeps working: another Backup is taken under it.
    let later = fx.backup();
    assert_eq!(meta(&fx.backups().join(later), GENERATION_KEY).as_deref(), Some(second.as_str()));
    fx.finish();
}

/// Case B: another valid identity is carried, not replaced by the live one.
#[test]
fn a_backup_of_another_identity_carries_it() {
    let fx = Fixture::new();
    let backup = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |conn| {
        conn.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", params![OTHER, IDENTITY_KEY]).unwrap();
    });
    let [prepared, installed, settled] = restore(&fx, &backup);
    assert_eq!(prepared["identity"], "carried");
    assert_eq!((installed["outcome"].as_str(), settled["outcome"].as_str()), (Some("installed"), Some("settled")), "{installed}");
    assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(OTHER));
    assert_ne!(generation_of(&installed), fx.generation);
    fx.finish();
}

/// Case C with MS-WP4-D01-R2: a supported historical Backup without identity
/// is migrated, bound to the current workspace (scenario F) and adopted
/// without one: nothing enrolls it.
#[test]
fn a_historical_backup_without_identity_is_adopted_without_enrollment() {
    let fx = Fixture::new();
    let backup = fx.historical("creatorcrate-2025-06-01T000000Z.sqlite", 20);
    let selected = fx.backups().join(&backup);
    let before = digest(&selected);
    let [prepared, installed, _] = restore(&fx, &backup);
    assert_eq!((prepared["identity"].as_str(), prepared["binding"].as_str()), (Some("absent"), Some("transferred")), "{prepared}");
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(meta(&fx.database, IDENTITY_KEY), None, "the absence is preserved");
    assert_eq!(meta(&fx.database, WORKSPACE_TOKEN_KEY), meta(&fx.database, WORKSPACE_TOKEN_KEY).filter(|token| token.len() == 64));
    assert_eq!(
        scalar(&fx.database, "SELECT COUNT(*) FROM schema_migrations") as usize,
        migration_files().len(),
        "every migration is applied"
    );
    let generation = generation_of(&installed);
    assert_ne!(generation, fx.generation);
    assert_eq!(fx.served_generation().unwrap(), generation);
    assert_eq!(digest(&selected), before, "the selected Backup is never written");
    fx.finish();
}

/// Case D with MS-WP4-D01-R3: a malformed identity refuses preparation; the
/// live installation, the Backup and the authority are as they were.
#[test]
fn a_malformed_identity_refuses_preparation_and_changes_nothing() {
    let fx = Fixture::new();
    let backup = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |conn| {
        conn.execute("UPDATE app_meta SET value = 'not-an-identity' WHERE key = ?1", [IDENTITY_KEY]).unwrap();
    });
    let before = digest(&fx.backups().join(&backup));
    let refused = prepare(&fx, &backup);
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("malformed_identity")), "{refused}");
    assert!(fx.restore_directories().is_empty(), "the private stage is discarded");
    assert_eq!(digest(&fx.backups().join(&backup)), before);
    assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(CURRENT));
    assert_eq!(fx.composition.generation(), fx.generation);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    assert!(!fx.authority.excluding() && matches!(fx.authority.slot().held, Held::Empty) && fx.engine.exclusion() == Exclusion::None);
    fx.finish();
}

/// Invalid, unsupported and unmanaged selections are refused before
/// anything is staged.
#[test]
fn invalid_and_unsupported_selections_are_refused_before_staging() {
    let fx = Fixture::new();
    let newer = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |conn| {
        conn.execute("INSERT INTO schema_migrations (filename, applied_at) VALUES ('999_future.sql', 'then')", []).unwrap();
    });
    let invalid = prepare(&fx, &newer);
    assert_eq!(invalid["outcome"], "invalid", "{invalid}");
    assert!(!invalid["errors"].as_array().unwrap().is_empty());
    fs::write(fx.backups().join("creatorcrate-2026-01-02T000000Z.sqlite"), b"").unwrap();
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-02T000000Z.sqlite")["outcome"], "invalid");
    fs::write(fx.backups().join("creatorcrate-2026-01-03T000000Z.sqlite"), b"not a database at all, but long enough").unwrap();
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-03T000000Z.sqlite")["outcome"], "invalid");
    symlink(fx.backups().join(&newer), fx.backups().join("creatorcrate-2026-01-04T000000Z.sqlite")).unwrap();
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-04T000000Z.sqlite")["outcome"], "invalid");
    fs::hard_link(&fx.database, fx.backups().join("creatorcrate-2026-01-05T000000Z.sqlite")).unwrap();
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-05T000000Z.sqlite")["refusal"], "active_database");
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-06T000000Z.sqlite")["refusal"], "not_found");
    assert_eq!(prepare(&fx, "app.db")["refusal"], "not_managed");
    assert_eq!(prepare(&fx, "../app.db")["refusal"], "not_managed");
    assert!(fx.restore_directories().is_empty());
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    fx.finish();
}

/// What the session observed of a Backup never decides about its Restore: a
/// corrupted Backup is refused by the preparation's own complete validation
/// whether nothing, a stale success or even a forged success is recorded for
/// it, and one nobody verified is restored.
#[test]
fn a_restore_validates_for_itself_whatever_was_observed() {
    let fx = Fixture::new();
    let managed = fx.composition.backups().unwrap();
    managed.attach_observations(fx.engine.resources()).unwrap();
    let listed = |name: &str| {
        let request = json!({ "filename": name });
        let read = crate::backup::read(Arc::clone(managed), "backup_inspect", request.as_object().unwrap()).unwrap();
        let id = fx.reads.submit_backup(crate::backup::READ_FAILED, read).unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            match fx.reads.query(id).unwrap() {
                crate::reads::View::Pending => assert!(Instant::now() < deadline),
                crate::reads::View::Completed(value) => {
                    fx.reads.release(id).unwrap();
                    return value["verification"]["status"].as_str().unwrap().to_owned();
                }
                crate::reads::View::Failed(code, message) => panic!("{code} {message}"),
            }
        }
    };
    let refused = |name: &str| {
        let prepared = prepare(&fx, name);
        assert_eq!(prepared["outcome"], "invalid", "{prepared}");
        assert!(!prepared["errors"].as_array().unwrap().is_empty(), "{prepared}");
        assert!(fx.restore_directories().is_empty());
    };
    let verify = |name: &str| run(&fx, json!({ "operation": "verify", "filename": name }));
    let corrupt = |path: &Path| {
        let mut bytes = fs::read(path).unwrap();
        let from = bytes.len() / 4;
        bytes[from..3 * from].fill(0xFF);
        fs::write(path, bytes).unwrap();
    };

    // Nothing recorded.
    let bad = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |_| {});
    let path = fx.backups().join(&bad);
    let good = fs::read(&path).unwrap();
    corrupt(&path);
    assert_eq!(listed(&bad), "unverified");
    refused(&bad);
    // Verified, then corrupted.
    fs::write(&path, good).unwrap();
    assert_eq!(verify(&bad)["outcome"], "verified");
    corrupt(&path);
    refused(&bad);
    // Recorded as verified although its content is corrupt.
    managed.record_verified(&bad);
    assert_eq!(listed(&bad), "verified");
    refused(&bad);
    assert_eq!(verify(&bad)["outcome"], "failed");
    refused(&bad);

    // Nobody verified this one; installing it forgets everything.
    let backup = fx.backup();
    assert_eq!(listed(&backup), "unverified");
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    assert_eq!(listed(&bad), "failed", "a preparation changes no observation");
    assert_eq!(install(&fx, &token)["outcome"], "installed");
    managed.record_verified(&backup);
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!((listed(&bad), listed(&backup)), ("unverified".to_owned(), "unverified".to_owned()));
    fx.finish();
}

/// Preparation is private: the live installation keeps serving and taking
/// Backups while a preparation is held; one preparation at a time;
/// installation and settlement require its token.
#[test]
fn a_held_preparation_leaves_the_installation_serving() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let prepared = prepare(&fx, &backup);
    let token = prepared["token"].as_str().unwrap().to_owned();
    assert_eq!(fx.restore_directories().len(), 1);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    let other = fx.backup();
    assert_eq!(prepare(&fx, &other)["refusal"], "preparation_held");
    assert_eq!(install(&fx, "0".repeat(32).as_str())["refusal"], "not_prepared");
    assert_eq!(settle(&fx, "0".repeat(32).as_str())["refusal"], "not_held");
    // An unused preparation is settled away, leaving everything as it was.
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert!(fx.restore_directories().is_empty());
    assert_eq!(fx.composition.generation(), fx.generation);
    fx.finish();
}

/// Installation waits for no other accepted work: it is refused, changing
/// nothing, while another job of the session is accepted, and succeeds once
/// it is alone.
#[test]
fn installation_is_refused_while_other_work_is_accepted() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    // The installation is selected and waits at its gate; another Backup
    // job is accepted and waits at its own.
    let (installing, gate) = gated(&fx);
    let work = Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned())));
    let waiting = fx.engine.submit_gated(fx.engine_submission(), GRANT, work).unwrap().id;
    waiting_token(&fx.engine, waiting);
    let refused = outcome(&terminal(&fx.engine, deliver(&fx, installing, &gate, json!({ "operation": "restore_install", "token": token }))));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("conflict")), "{refused}");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    // A pre-replacement refusal discards the unused preparation at once; its
    // token never authorizes an installation again.
    assert!(fx.restore_directories().is_empty());
    assert!(matches!(fx.authority.slot().held, Held::Empty));
    fx.engine.cancel(waiting).unwrap();
    terminal(&fx.engine, waiting);
    assert_eq!(install(&fx, &token)["refusal"], "not_prepared");
    assert_eq!(discard(&fx, &token)["outcome"], "discarded", "a repeated discard is answered as the first ended");
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let installed = install(&fx, &token);
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    fx.finish();
}

/// The frontend's database connections must be confirmed closed: with this
/// process's own group named as the frontend's, whose session services hold
/// the database open, installation is refused before anything closes.
#[test]
fn an_open_frontend_connection_refuses_installation() {
    // SAFETY: getpgrp has no preconditions.
    let group = unsafe { libc::getpgrp() };
    let fx = Fixture::with_frontend(Some(group));
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let refused = install(&fx, &token);
    assert_eq!(refused["refusal"], "frontend_open", "{refused}");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    assert!(fx.restore_directories().is_empty(), "the refused preparation is discarded");
    assert_eq!(settle(&fx, &token)["outcome"], "settled", "its client's settlement finds nothing left");
    fx.finish();
}

/// A descriptor of this process that still refers to the database after
/// the session's services closed leaves the replacement unconfirmed: the
/// original is reopened for its own generation, nothing moved.
#[test]
fn an_unconfirmed_closure_reopens_the_original() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let holder = read_only(&fx.database);
    let refused = install(&fx, &token);
    assert_eq!(refused["refusal"], "closure_unconfirmed", "{refused}");
    assert_eq!(generation_of(&refused), fx.generation);
    drop(holder);
    // The services were closed and reopened: the original is adopted again
    // by its client before new work is admitted.
    assert_eq!(fx.engine.exclusion(), Exclusion::Adopting(crate::backup::KIND));
    assert_eq!(fx.served_generation(), Err(crate::reads::Refused::Replacing));
    assert_eq!(fx.composition.generation(), fx.generation);
    assert_eq!(meta(&fx.database, GENERATION_KEY).as_deref(), Some(fx.generation.as_str()));
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    assert!(fx.restore_directories().is_empty());
    fx.finish();
}

/// An installed database that fails verification is set aside, the original
/// returned and reopened for its own generation ("recovered"); the
/// material stays protected, and startup would refuse it, until settlement.
#[test]
fn a_failed_installation_returns_the_original() {
    let fx = Fixture::new();
    let backup = fx.backup();
    connection(&fx.database)
        .execute("INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (9, 'live', '9-live', 'tbd', 'images', '9-live')", [])
        .unwrap();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let directory = fx.restore_directories().pop().unwrap();
    // The prepared stage no longer holds the generation it was prepared for.
    let stage = connection(&directory.join(STAGE));
    stage.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", params!["9".repeat(32), GENERATION_KEY]).unwrap();
    stage.close().unwrap();
    let recovered = install(&fx, &token);
    assert_eq!(recovered["outcome"], "recovered", "{recovered}");
    assert_eq!(generation_of(&recovered), fx.generation);
    assert_eq!(fx.engine.exclusion(), Exclusion::Adopting(crate::backup::KIND));
    assert_eq!(fx.composition.generation(), fx.generation);
    assert_eq!(scalar(&fx.database, "SELECT COUNT(*) FROM projects WHERE id = 9"), 1, "the original is the live database");
    let (unsettled, _) = examine_material(&fx.database).unwrap();
    assert_eq!(unsettled, vec![Material { directory: directory.clone(), original: false, candidate: true, database_present: true }]);
    // Recovered, unadopted material is never discarded as a preparation, by
    // its token or its reference, and is never observed as reversible.
    assert_eq!(discard(&fx, &token)["refusal"], "not_reversible");
    assert_eq!(discard_observed(&fx, &hex(&reference_of(token.as_bytes())))["refusal"], "not_reversible");
    assert_eq!((observe(&fx)["held"].as_str(), observe(&fx)["reference"].as_str()), (Some("adopting"), None));
    assert!(directory.join(CANDIDATE).exists());
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    assert!(fx.restore_directories().is_empty());
    fx.finish();
}

const LEGACY_GROUP: &str = "00000001-0000-4000-8000-000000000001";
const LEGACY_ID: &str = "00000001000040008000000000000001";
const ORIGIN: &str = "SELECT generation || ':' || phase FROM native_operations WHERE label = 'legacy-convert'";

/// Project 5 with a checkpointed legacy group, its public tracking and the
/// gate of its writer, and project 6 with a gate alone.
fn seed_legacy(conn: &Connection) {
    conn.execute_batch(&format!(
        "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES
             (5, 'legacy', '5-legacy', 'tbd', 'images', '5-legacy'), (6, 'gate', '6-gate', 'tbd', 'images', '6-gate');
         INSERT INTO processing_recovery_mutation_groups
             (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at, updated_at)
             VALUES ('{LEGACY_GROUP}', 5, 'convert', 'run', 'asset:1', 'public-create', '2026-11-20T10:00:00.000Z',
                     '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z');
         INSERT INTO processing_recovery_evidence
             (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path, source_path,
              destination_path, lifecycle, created_at, updated_at)
             VALUES ('evidence', 5, '{LEGACY_GROUP}', 'published-output', 'conversion-publication-pending', 'b.webp', 'b.png',
                     'b.webp', 'intent', '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z');
         INSERT INTO app_meta (key, value) VALUES
             ('processing.recovery_required.v1.project.5', '{{\"version\":1,\"since\":\"2026-11-20T10:00:00.000Z\",\"hold\":\"h\"}}'),
             ('processing.recovery_required.v1.project.6', '{{\"version\":1,\"since\":\"2026-11-20T10:00:00.000Z\"}}');"
    ))
    .unwrap();
}

fn legacy_left(path: &Path) -> i64 {
    scalar(
        path,
        "SELECT (SELECT count(*) FROM processing_recovery_mutation_groups) + (SELECT count(*) FROM processing_recovery_evidence)
              + (SELECT count(*) FROM app_meta WHERE key LIKE 'processing.recovery_required.v1.project.%')",
    )
}

fn stored(path: &Path, sql: &str) -> Option<String> {
    read_only(path).query_row(sql, [], |row| row.get(0)).optional().unwrap()
}

/// The legacy records of a Backup are adopted in its private stage before the
/// generation is rotated: in the restored database they hold the Backup's
/// generation, never the new one, and the installation being replaced and the
/// Backup itself keep theirs until then.
#[test]
fn a_restore_adopts_the_backups_legacy_records_in_their_own_generation() {
    let fx = Fixture::adopting();
    seed_legacy(&connection(&fx.database));
    let backup = fx.backup();
    // The Backup is of an earlier generation than the installation's.
    let source = "abcdefabcdefabcdefabcdefabcdefab";
    let file = connection(&fx.backups().join(&backup));
    file.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", params![source, GENERATION_KEY]).unwrap();
    file.close().unwrap();
    let kept = digest(&fx.backups().join(&backup));

    let prepared = prepare(&fx, &backup);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    assert_eq!(legacy_left(&fx.database), 4, "the live installation is untouched by a preparation");
    let token = prepared["token"].as_str().unwrap().to_owned();
    let installed = install(&fx, &token);
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");

    let rotated = fx.composition.generation();
    assert!(rotated != source && rotated != fx.generation);
    assert_eq!(meta(&fx.database, GENERATION_KEY).as_deref(), Some(rotated.as_str()));
    assert_eq!(stored(&fx.database, ORIGIN), Some(format!("{source}:attention")));
    assert_eq!(
        scalar(&fx.database, &format!("SELECT count(*) FROM native_operations WHERE origin = 'legacy' AND generation = '{source}'")),
        2,
        "the group, and the gate that restricted nothing"
    );
    assert_eq!(scalar(&fx.database, "SELECT count(*) FROM native_operation_items WHERE path = 'b.webp' AND pending = 1"), 1);
    assert_eq!(legacy_left(&fx.database), 0);
    assert_eq!(meta(&fx.database, SOURCES_KEY).as_deref(), Some("[]"));
    assert_eq!(digest(&fx.backups().join(&backup)), kept, "the Backup is never written");

    // Restoring a Backup that already holds the adopted records changes
    // neither their generation nor their number.
    let again = fx.backup();
    let [_, installed, settled] = restore(&fx, &again);
    assert_eq!((installed["outcome"].as_str(), settled["outcome"].as_str()), (Some("installed"), Some("settled")), "{installed}");
    assert_ne!(fx.composition.generation(), rotated);
    assert_eq!(stored(&fx.database, ORIGIN), Some(format!("{source}:attention")));
    assert_eq!(scalar(&fx.database, "SELECT count(*) FROM native_operations WHERE origin = 'legacy'"), 2);
    fx.finish();
}

/// The deployment's composition leaves the legacy records where the
/// application reads them, and records only which generation they came from;
/// an adoption after that Restore takes them for that generation's.
#[test]
fn a_dormant_restore_keeps_the_legacy_records_and_their_source() {
    let fx = Fixture::new();
    seed_legacy(&connection(&fx.database));
    let backup = fx.backup();
    let [prepared, installed, _] = restore(&fx, &backup);
    assert_eq!(installed["outcome"], "installed", "{prepared} {installed}");
    assert_eq!(legacy_left(&fx.database), 4);
    assert_eq!(scalar(&fx.database, "SELECT count(*) FROM native_operations"), 0);
    let sources: Value = serde_json::from_str(&meta(&fx.database, SOURCES_KEY).unwrap()).unwrap();
    assert_eq!((sources.as_array().unwrap().len(), sources[0]["generation"].as_str()), (1, Some(fx.generation.as_str())));

    let mut store = Store::open_expecting(&fx.database, &fx.composition.generation()).unwrap();
    let (adopted, ended) = adoption::adopt_quiescent(&mut store, crate::recovery::job::PRODUCTION_ROOT_LABEL, &mut || false);
    ended.unwrap();
    store.close().unwrap();
    assert_eq!((adopted.groups, adopted.gates, adopted.historical, adopted.left), (1, 1, 2, 0), "{adopted}");
    assert_eq!(stored(&fx.database, ORIGIN), Some(format!("{}:attention", fx.generation)));
    fx.finish();
}

/// Adoption adds no refusal: a Backup from before the installation adopted
/// and settled the same group restores as it did, and one that omits the
/// installation's unsettled record is refused as before.
#[test]
fn an_adopted_group_the_installation_already_knows_changes_no_comparison() {
    let fx = Fixture::adopting();
    seed_legacy(&connection(&fx.database));
    let backup = fx.backup();
    let mut store = Store::open_expecting(&fx.database, &fx.generation).unwrap();
    let (adopted, ended) = adoption::adopt_quiescent(&mut store, crate::recovery::job::PRODUCTION_ROOT_LABEL, &mut || false);
    ended.unwrap();
    store.close().unwrap();
    assert_eq!(adopted.groups, 1);
    let refused = prepare(&fx, &backup);
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("unsettled_omitted")), "{refused}");
    connection(&fx.database)
        .execute("UPDATE native_operations SET phase = 'settled', outcome = 'kept' WHERE operation_id = ?1", [LEGACY_ID])
        .unwrap();
    let [_, installed, _] = restore(&fx, &backup);
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(stored(&fx.database, ORIGIN), Some(format!("{}:attention", fx.generation)));
    assert_eq!(scalar(&fx.database, &format!("SELECT count(*) FROM native_operations WHERE operation_id = '{LEGACY_ID}'")), 0, "a new identifier");
    assert_eq!(
        stored(&fx.database, "SELECT json_extract(legacy, '$.group') FROM native_operations WHERE label = 'legacy-convert'").as_deref(),
        Some(LEGACY_GROUP)
    );
    fx.finish();
}

/// A preparation that fails while it adopts, one that is discarded, and an
/// installation that is rolled back each leave the installation's own legacy
/// records and their owner exactly as they were.
#[test]
fn a_failed_restore_leaves_the_prior_legacy_authority() {
    let fx = Fixture::adopting();
    seed_legacy(&connection(&fx.database));
    let backup = fx.backup();
    let failing = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail BEFORE DELETE ON processing_recovery_mutation_groups BEGIN SELECT RAISE(ABORT, 'the stage fails'); END",
        )
        .unwrap();
    });
    let failed = prepare(&fx, &failing);
    assert_eq!((failed["outcome"].as_str(), failed["stage"].as_str()), (Some("failed"), Some("transformation")), "{failed}");
    assert!(fx.restore_directories().is_empty());

    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    assert_eq!(discard(&fx, &token)["outcome"], "discarded");
    assert_eq!(legacy_left(&fx.database), 4);

    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let stage = connection(&fx.restore_directories().pop().unwrap().join(STAGE));
    stage.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", params!["9".repeat(32), GENERATION_KEY]).unwrap();
    stage.close().unwrap();
    let recovered = install(&fx, &token);
    assert_eq!(recovered["outcome"], "recovered", "{recovered}");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(meta(&fx.database, GENERATION_KEY), Some(fx.generation.clone()));
    assert_eq!((legacy_left(&fx.database), scalar(&fx.database, "SELECT count(*) FROM native_operations")), (4, 0));
    assert_eq!(meta(&fx.database, SOURCES_KEY), None);
    fx.finish();
}

/// A preparation's structure reservation is bounded and released.
#[test]
fn the_structure_reservation_is_bounded_and_released() {
    let fx = Fixture::new();
    let bytes = Restoring::structure_bytes(&fx.database);
    let comparing = Restoring::comparison_bytes(&Request::Install { token: String::new() });
    assert_eq!(comparing, workspace::COMPARISON_BYTES);
    assert_eq!(Restoring::comparison_bytes(&Request::Observe), 0);
    assert!(bytes + comparing < 1 << 20, "{bytes}");
    eprintln!(
        "restore structure reservation: {bytes} bytes, {} with a comparison, for {} ({} path bytes)",
        bytes + comparing,
        fx.database.display(),
        fx.database.as_os_str().len()
    );
    let backup = fx.backup();
    let [_, installed, _] = restore(&fx, &backup);
    assert_eq!(installed["outcome"], "installed");
    for resource in [Resource::Structures, Resource::Specifications, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    fx.finish();
}

// ---- Exclusion, preparation ownership, closure and bounded processing ----

/// Test-only fault injection: a hook run by an installation of `database`
/// just before the installed database's write owner is started.
pub(super) mod fault {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    type Hook = Box<dyn Fn() + Send>;
    static BEFORE_REOPEN: Mutex<Option<(PathBuf, Hook)>> = Mutex::new(None);

    pub(in crate::restore) fn before_reopen(database: &Path) {
        let hook = BEFORE_REOPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((path, hook)) = hook.as_ref()
            && path == database
        {
            hook();
        }
    }

    pub(super) fn install(database: &Path, hook: Hook) {
        *BEFORE_REOPEN.lock().unwrap() = Some((database.to_owned(), hook));
    }

    pub(super) fn clear() {
        *BEFORE_REOPEN.lock().unwrap() = None;
    }
}

/// A read of the session's read service that holds its thread, and so the
/// service's suspension, until the returned sender is used or dropped.
fn hold_read(fx: &Fixture) -> std::sync::mpsc::Sender<()> {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (started, starting) = std::sync::mpsc::channel::<()>();
    let read: crate::reads::Read = Box::new(move |_store: &Store| {
        let _ = started.send(());
        let _ = released.recv();
        Ok(json!({}))
    });
    fx.reads.submit("read_failed", read).unwrap();
    starting.recv_timeout(WAIT).expect("the held read started");
    release
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn structures(fx: &Fixture) -> u64 {
    fx.engine.resources().in_use(Resource::Structures).bytes
}

/// R1-F01 and R1-F03: a competing submission held across the former race
/// boundary is either admitted first, so the installation refuses the
/// conflict, or refused once the installation has excluded new work; the
/// exclusion holds until the client settles its adoption (only Backup jobs
/// admitted, each refused at its start but the settlement; reads refused);
/// settlement is bound to the adopted generation; afterwards ordinary work
/// proceeds.
#[test]
fn replacement_exclusion_is_decided_with_admission_and_held_through_adoption() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let competing = || Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned())));

    // Admitted first: the installation refuses the conflict and changes nothing.
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let (installing, gate) = gated(&fx);
    let first = fx.engine.submit_gated(fx.engine_submission(), GRANT, competing()).unwrap().id;
    let refused = outcome(&terminal(&fx.engine, deliver(&fx, installing, &gate, json!({ "operation": "restore_install", "token": token }))));
    assert_eq!(refused["refusal"], "conflict", "{refused}");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    fx.engine.cancel(first).unwrap();
    terminal(&fx.engine, first);

    // Excluded first: a held read keeps the installation closing, excluded;
    // the competing submission, prepared before, is refused.
    let entered = competing();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let release = hold_read(&fx);
    let installing = submit(&fx, json!({ "operation": "restore_install", "token": token }));
    eventually("the installation excludes new work", || fx.engine.exclusion() == Exclusion::Replacing);
    assert_eq!(fx.engine.submit_gated(fx.engine_submission(), GRANT, entered).unwrap_err(), crate::jobs::AdmissionError::Excluded);
    assert_eq!(fx.engine.submit(fx.engine_submission(), "p", Work::Test(Box::new(|_| Ok(())))).unwrap_err(), crate::jobs::AdmissionError::Excluded);
    eventually("reads are refused once new work is excluded", || fx.served_generation() == Err(crate::reads::Refused::Replacing));
    drop(release);
    let installed = outcome(&terminal(&fx.engine, installing));
    assert_eq!(installed["outcome"], "installed", "{installed}");
    let adopted = generation_of(&installed);

    // Installed, unadopted: only Backup jobs are admitted, and those refuse
    // all but the settlement; reads stay refused.
    assert_eq!(fx.engine.exclusion(), Exclusion::Adopting(crate::backup::KIND));
    assert_eq!(fx.engine.submit(fx.engine_submission(), "p", Work::Test(Box::new(|_| Ok(())))).unwrap_err(), crate::jobs::AdmissionError::Excluded);
    let ordinary = terminal(&fx.engine, submit(&fx, json!({ "operation": "create" })));
    assert!(matches!(&ordinary.state, crate::jobs::JobState::Failed(why) if why.contains("being replaced or adopted")), "{ordinary:?}");
    assert_eq!(fx.served_generation(), Err(crate::reads::Refused::Replacing));
    assert_eq!(discard(&fx, &token)["refusal"], "not_reversible", "installed material is never discarded");
    let adopting = hex(&reference_of(token.as_bytes()));
    assert_eq!(discard_observed(&fx, &adopting)["refusal"], "not_reversible", "nor by its reference");
    assert_eq!(observe(&fx)["held"], "adopting");
    assert!(observe(&fx)["reference"].is_null(), "only a reversible preparation is observed with a reference");
    // Settlement names the adopted generation.
    let mismatched = run(&fx, json!({ "operation": "restore_settle", "token": token, "generation": fx.generation }));
    assert_eq!(mismatched["refusal"], "generation_mismatch", "{mismatched}");
    let unnamed = run(&fx, json!({ "operation": "restore_settle", "token": token }));
    assert_eq!(unnamed["refusal"], "generation_mismatch", "{unnamed}");
    assert_eq!(fx.engine.exclusion(), Exclusion::Adopting(crate::backup::KIND));
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    // A repeated settlement, as after a lost reply, is answered as settled.
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(fx.engine.exclusion(), Exclusion::None);
    assert_eq!(fx.served_generation().unwrap(), adopted);
    fx.backup(); // ordinary work proceeds
    fx.finish();
}

/// The index of generated images across a Restore: a change accepted before it
/// ends first, none is accepted and nothing is read while the database is
/// being replaced, and what was asked about the database before is refused in
/// the one that replaced it, where it arrives and in the transaction alike.
#[test]
fn the_index_of_generated_images_belongs_to_one_database() {
    use crate::publications::{CHANGE, GRANT, KIND, Publishing, READ};
    let fx = Fixture::new();
    let backup = fx.backup();
    let request = |generation: &str| {
        json!({ "type": CHANGE, "id": 1, "submission": 1, "generation": generation, "operation": "clear_intent", "project_id": 1, "asset_id": 1, "intent_id": "x" })
            .to_string()
            .into_bytes()
    };
    let asked = |generation: &str| Publishing::accept(&request(generation), &fx.composition, fx.engine.resources());
    let work = |publishing| Work::Continuation(Box::new(publishing));
    let told = |id| crate::publications::summary(terminal(&fx.engine, id).result.as_ref().unwrap()).unwrap()[KIND].clone();

    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let (during, after) = (asked(&fx.generation).unwrap(), asked(&fx.generation).unwrap());
    let before = fx.engine.submit_issuance(fx.engine_submission(), GRANT, work(asked(&fx.generation).unwrap())).unwrap().id;
    assert_eq!(told(before)["applied"], json!({ "cleared": false }));
    fx.engine.release(before).unwrap();

    let release = hold_read(&fx);
    let installing = submit(&fx, json!({ "operation": "restore_install", "token": token }));
    eventually("the installation excludes new work", || fx.engine.exclusion() == Exclusion::Replacing);
    assert_eq!(fx.engine.submit_issuance(fx.engine_submission(), GRANT, work(during)).unwrap_err(), crate::jobs::AdmissionError::Excluded);
    drop(release);
    let installed = outcome(&terminal(&fx.engine, installing));
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");

    assert_eq!(asked(&fx.generation).unwrap_err().0, "generation_changed");
    let read = json!({ "type": READ, "id": 1, "generation": fx.generation, "operation": "intents" }).to_string();
    assert_eq!(crate::publications::read(read.as_bytes(), &fx.composition).err().unwrap().0, "generation_changed");
    let stale = fx.engine.submit_issuance(fx.engine_submission(), GRANT, work(after)).unwrap().id;
    assert_eq!(told(stale)["refusal"], "generation_changed");
    fx.engine.release(stale).unwrap();
    let adopted = generation_of(&installed);
    let current = fx.engine.submit_issuance(fx.engine_submission(), GRANT, work(asked(&adopted).unwrap())).unwrap().id;
    assert_eq!(told(current)["outcome"], "committed");
    fx.engine.release(current).unwrap();

    // The record the Restore left is one the index's own steps go on from:
    // nothing is imported, and every image is made again.
    let step = |generation: &str, more: Value| {
        let mut request = json!({ "type": CHANGE, "id": 1, "submission": 1, "generation": generation });
        for (name, value) in more.as_object().unwrap() {
            request[name] = value.clone();
        }
        Publishing::accept(request.to_string().as_bytes(), &fx.composition, fx.engine.resources())
    };
    let run = |more: Value| {
        let id = fx.engine.submit_issuance(fx.engine_submission(), GRANT, work(step(&adopted, more).unwrap())).unwrap().id;
        let told = told(id);
        fx.engine.release(id).unwrap();
        told["applied"].clone()
    };
    assert_eq!(step(&fx.generation, json!({ "operation": "admit_repair" })).unwrap_err().0, "generation_changed");
    let left = meta(&fx.database, "images.publication_lifecycle.v1").unwrap();
    assert_eq!(run(json!({ "operation": "initialize_lifecycle" }))["lifecycle"], json!(left));
    assert_eq!(run(json!({ "operation": "import", "asset_id": 1, "outcome": "missing" }))["decided"], json!(null));
    assert_eq!(run(json!({ "operation": "admit_repair" })), json!({ "admission": "queued" }));
    let rebuild: Value = serde_json::from_str(&meta(&fx.database, "images.project_rebuild.v1").unwrap()).unwrap();
    assert_eq!((&rebuild["reason"], &rebuild["phase"]), (&json!("publication-repair"), &json!("queued")));
    fx.finish();
}

/// R1-F01: under concurrent submissions, every submission that begins once
/// the exclusion is confirmed is refused, and the exclusion is confirmed
/// only while nothing else is queued or running.
#[test]
fn concurrent_submissions_never_enter_a_confirmed_exclusion() {
    let fx = Fixture::new();
    let (restoring, _gate) = gated(&fx);
    let confirmed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let violations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let admitted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let submitters: Vec<_> = (0..4)
        .map(|_| {
            let (engine, confirmed, violations, admitted) =
                (Arc::clone(&fx.engine), Arc::clone(&confirmed), Arc::clone(&violations), Arc::clone(&admitted));
            let submission = || fx.engine_submission();
            let numbers: Vec<u64> = (0..400).map(|_| submission()).collect();
            std::thread::spawn(move || {
                for number in numbers {
                    let began_excluded = confirmed.load(std::sync::atomic::Ordering::SeqCst);
                    match engine.submit(number, "p", Work::Test(Box::new(|_| Ok(())))) {
                        Ok(job) => {
                            admitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            if began_excluded {
                                violations.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            let _ = engine.cancel(job.id);
                        }
                        Err(crate::jobs::AdmissionError::Excluded | crate::jobs::AdmissionError::Duplicate) => {}
                        Err(other) => panic!("{other:?}"),
                    }
                }
            })
        })
        .collect();
    let deadline = Instant::now() + WAIT;
    loop {
        if fx.engine.exclude_alone(restoring) {
            confirmed.store(true, std::sync::atomic::Ordering::SeqCst);
            break;
        }
        assert!(Instant::now() < deadline, "never alone");
        std::thread::yield_now();
    }
    for submitter in submitters {
        submitter.join().unwrap();
    }
    assert_eq!(violations.load(std::sync::atomic::Ordering::SeqCst), 0);
    eprintln!("admitted before the exclusion: {}", admitted.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(fx.engine.exclusion(), Exclusion::Replacing);
    fx.engine.end_exclusion();
    fx.engine.cancel(restoring).unwrap();
    fx.finish();
}

/// The session's own background work: it goes on until it is asked to stop,
/// or, with a receiver, blocks its worker until that is sent to.
struct Background(Option<std::sync::mpsc::Receiver<()>>);

impl Continuation for Background {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        if let Some(blocked) = &self.0 {
            let _ = blocked.recv();
            return Next::Done(Ok(()));
        }
        std::thread::sleep(Duration::from_millis(1));
        if execution.stop_requested() { Next::Done(Ok(())) } else { Next::Await(self, Wait::Yield) }
    }
}

/// A Restore is never refused for the session's own background work: that
/// work stops before the preparation compares the records and before the
/// installation excludes everything else. While a Restore is held or adopted
/// none is entered through the authority.
#[test]
fn a_restore_is_not_refused_for_background_work_which_stops_for_it() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let enter = || fx.engine.enter_background("7", Box::new(Background(None)));
    let state = |job: u64| fx.engine.status(job).unwrap().state;
    let first = fx.authority.while_idle(enter).unwrap().unwrap();
    assert_eq!(fx.engine.summary().running, 1);
    let prepared = prepare(&fx, &backup);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    assert_eq!(state(first), JobState::Cancelled);
    assert!(fx.authority.while_idle(enter).is_none(), "none while a preparation is held");

    // Entered around the authority, it still does not cost the installation.
    let second = enter().unwrap();
    let token = prepared["token"].as_str().unwrap();
    let installed = install(&fx, token);
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(state(second), JobState::Cancelled);
    assert_eq!(enter(), Err(BackgroundRefused::Closed), "nor before it is adopted");
    assert!(fx.authority.while_idle(enter).is_none());
    assert_eq!(settle(&fx, token)["outcome"], "settled");
    let third = fx.authority.while_idle(enter).unwrap().unwrap();
    assert!(fx.engine.background_yielded_by(Instant::now() + WAIT));
    assert_eq!(state(third), JobState::Cancelled);
    fx.finish();
}

/// Adoption belongs to the database that is served: a Restore stops what it is
/// doing, and in the restored database it begins from that one's own record,
/// taking the markers that are there over and replacing none.
#[test]
fn the_adoption_of_projects_begins_again_in_the_database_a_restore_serves() {
    use crate::ownership::background::tests::Driven;
    use crate::persistence::ownership::tests::adopted_in;
    let fx = Fixture::production();
    let directory = fx.scratch.path.join("projects/000001-p");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("project.json"), r#"{"schemaVersion":3,"id":1,"slug":"stale","assetCategories":[]}"#).unwrap();
    connection(&fx.database)
        .execute_batch("INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (1, 'p', 'p', 'tbd', 'images', '000001-p')")
        .unwrap();
    let row = || {
        let sql = "SELECT token FROM project_directory_ownership WHERE project_id = 1 AND state = 'bound'";
        connection(&fx.database).query_row(sql, [], |row| row.get::<_, String>(0)).ok()
    };
    // Of before the projects were adopted.
    let older = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |_| {});
    let mut driven = Driven::new(&fx.engine, &fx.composition);
    driven.until("it is adopted", || row().is_some() && adopted_in(&fx.database, &fx.generation));
    let (token, marker) = (row().unwrap(), fs::read(directory.join(".creatorcrate-owner")).unwrap());

    let prepared = prepare(&fx, &older);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let held = prepared["token"].as_str().unwrap();
    assert_eq!(install(&fx, held)["outcome"], "installed");
    let generation = fx.composition.generation();
    assert_ne!(generation, fx.generation);
    // Nothing is entered before the restored database is adopted, whatever is
    // due, so nothing of it is ready.
    for _ in 0..20 {
        driven.later(Duration::from_secs(3_600));
        assert!(driven.turn());
    }
    assert!(row().is_none() && !adopted_in(&fx.database, &generation));
    assert_eq!(settle(&fx, held)["outcome"], "settled");
    driven.until("it is adopted again", || row().is_some() && adopted_in(&fx.database, &generation));
    assert_eq!((row().unwrap(), fs::read(directory.join(".creatorcrate-owner")).unwrap()), (token, marker));
    fx.finish();
}

/// The Watermarks too are of the database that is served: a Restore stops the
/// scan that is under way, nothing is scanned while it is not settled, and the
/// restored database is then told what is there now.
#[test]
fn the_watermarks_are_scanned_again_for_the_database_a_restore_serves() {
    use crate::ownership::background::tests::Driven;
    let fx = Fixture::production();
    let place = fx.scratch.path.join("projects/watermarks");
    fs::create_dir(&place).unwrap();
    fs::write(place.join("kept.png"), crate::archive::tests::png(2, 1)).unwrap();
    let recorded = || {
        let sql = "SELECT coalesce(group_concat(display_name || ' ' || source_relative_path || ' ' || source_present, '|'), '')
                   FROM (SELECT * FROM watermarks ORDER BY source_relative_path)";
        connection(&fx.database).query_row(sql, [], |row| row.get::<_, String>(0)).unwrap()
    };
    let older = fx.derived("creatorcrate-2026-01-01T000000Z.sqlite", |conn| {
        conn.execute_batch(&format!(
            "INSERT INTO watermarks (display_name, storage_key, sha256, width, height, source_relative_path, source_present)
             VALUES ('Given', 's', '{0}', 1, 1, 'kept.png', 1), ('Gone', 't', '{0}', 1, 1, 'gone.png', 1)",
            "a".repeat(64)
        ))
        .unwrap();
    });
    let mut driven = Driven::new(&fx.engine, &fx.composition);
    driven.until("it is scanned", || recorded().ends_with("kept.png 1"));
    // The next scan has long to go.
    for n in 0..4 {
        fs::File::create(place.join(format!("huge-{n}.png"))).unwrap().set_len(i32::MAX as u64).unwrap();
    }
    driven.rescan();
    let prepared = prepare(&fx, &older);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let held = prepared["token"].as_str().unwrap();
    assert_eq!(install(&fx, held)["outcome"], "installed");
    for n in 0..4 {
        fs::remove_file(place.join(format!("huge-{n}.png"))).unwrap();
    }
    for _ in 0..20 {
        driven.later(Duration::from_secs(3_600));
        assert!(driven.turn());
    }
    assert_eq!(recorded(), "Gone gone.png 1|Given kept.png 1", "not before it is adopted");
    assert_eq!(settle(&fx, held)["outcome"], "settled");
    driven.until("it is scanned again", || recorded() == "Gone gone.png 0|Given kept.png 1");
    fx.finish();
}

/// Background work that cannot stop, such as a physical call on storage that
/// does not return, is met as any accepted work is: the installation is
/// refused after a bounded wait and changes nothing.
#[test]
fn an_installation_does_not_replace_the_database_under_a_call_that_does_not_return() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let (release, blocked) = std::sync::mpsc::channel();
    let job = fx.engine.enter_background("7", Box::new(Background(Some(blocked)))).unwrap();
    let began = Instant::now();
    let refused = install(&fx, &token);
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("conflict")), "{refused}");
    assert!(began.elapsed() < BACKGROUND_YIELD + Duration::from_secs(5));
    assert_eq!(fx.served_generation().unwrap(), fx.generation);
    release.send(()).unwrap();
    assert!(fx.engine.background_yielded_by(Instant::now() + WAIT));
    assert_eq!(fx.engine.status(job).unwrap().state, JobState::Cancelled);
    fx.finish();
}

/// R1-F02, R1-F11 and C1-R1-F01: a preparation whose token was lost (its
/// reply, or a discard that never arrived) never blocks later Restores and
/// is discarded only as itself. An observation reports it, by a recovery
/// reference and never its token; a discard of that reference removes that
/// preparation, its reply lost or not; a retried or delayed discard of it
/// never touches a later preparation, which installs as prepared; the stale
/// token and the reference authorize nothing. The authority's record is
/// covered by its own reservation from preparation to discard or
/// settlement, never beyond.
#[test]
fn a_lost_preparation_is_discarded_and_restore_stays_available() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let retained = Restoring::retained_bytes(&fx.database);
    assert_eq!(observe(&fx)["held"], "none");

    // 1. A preparation whose reply is lost: its token never reaches the client.
    let lost = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    assert_eq!(structures(&fx), retained, "the held preparation's record is covered");
    let first = fx.restore_directories().pop().unwrap();
    // R1-F06: the held stage is one standalone rollback-journal file.
    let header = fs::read(first.join(STAGE)).unwrap();
    assert_eq!((header[18], header[19]), (1, 1), "the stage is not in WAL mode");
    for suffix in SIDECARS {
        assert!(!with_suffix(&first.join(STAGE), suffix).exists(), "{suffix}");
    }
    assert_eq!(prepare(&fx, &backup)["refusal"], "preparation_held");

    // 2. The authorized observation of that specific preparation.
    let a = observed_reference(&fx);
    assert_eq!(a, hex(&reference_of(lost.as_bytes())));
    assert_eq!(observed_reference(&fx), a, "an observation changes nothing");

    // 9. Its reference never authorizes the installation, and refusing it
    // leaves the preparation held.
    assert_eq!(install(&fx, &a)["refusal"], "not_prepared");
    assert_eq!(fx.restore_directories(), vec![first.clone()]);

    // 3 and 4. The bound discard of A; its successful reply is lost.
    let discarded = discard_observed(&fx, &a);
    assert_eq!((discarded["outcome"].as_str(), discarded["reference"].as_str()), (Some("discarded"), Some(a.as_str())), "{discarded}");
    assert!(discarded["token"].is_null(), "a discard by reference never reports the token: {discarded}");
    assert!(fx.restore_directories().is_empty());
    assert_eq!(structures(&fx), 0);
    assert_eq!(install(&fx, &lost)["refusal"], "not_prepared", "a discarded token never installs");
    // Its retry, as after the lost reply, keeps its target and is answered
    // as the discard ended.
    assert_eq!(discard_observed(&fx, &a)["outcome"], "discarded");
    assert_eq!(discard(&fx, &lost)["outcome"], "discarded");
    assert_eq!(observe(&fx)["held"], "none");

    // 5. Preparation B, with a first discard of A already admitted: it waits
    // at its gate as B's job does at its own, and its specification, delayed,
    // is delivered only once B exists.
    let (preparing, prepare_gate) = gated(&fx);
    let delayed = fx
        .engine
        .submit_gated(fx.engine_submission(), GRANT, Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned()))))
        .unwrap()
        .id;
    waiting_token(&fx.engine, delayed);
    let b_prepared = outcome(&terminal(&fx.engine, deliver(&fx, preparing, &prepare_gate, json!({ "operation": "restore_prepare", "filename": backup }))));
    let token = b_prepared["token"].as_str().unwrap_or_else(|| panic!("{b_prepared}")).to_owned();
    let second = fx.restore_directories();
    assert_eq!(second.len(), 1);
    // 7. The delayed first discard of A, executed after B exists, leaves B
    // intact.
    let gate = waiting_token(&fx.engine, delayed);
    let late = outcome(&terminal(&fx.engine, deliver(&fx, delayed, &gate, json!({ "operation": "restore_discard", "reference": a }))));
    assert_eq!(late["outcome"], "discarded", "answered as A's own discard ended: {late}");
    assert_eq!(fx.restore_directories(), second, "B is never discarded by a request for A");
    let b = observed_reference(&fx);
    assert_ne!(a, b);

    // 6. A retried discard of A leaves B intact.
    assert_eq!(discard_observed(&fx, &a)["outcome"], "discarded", "answered as A's own discard ended");
    assert_eq!(discard(&fx, &lost)["outcome"], "discarded");
    assert_eq!(fx.restore_directories(), second, "B is never discarded by a request for A");
    assert_eq!(observed_reference(&fx), b);
    assert_eq!(structures(&fx), retained);
    // 9. B's reference never installs it either.
    assert_eq!(install(&fx, &b)["refusal"], "not_prepared");
    assert_eq!(fx.restore_directories(), second);

    // 8. The preserved B installs, and settles, as prepared.
    let installed = install(&fx, &token);
    assert_eq!(installed["outcome"], "installed", "{installed}");
    assert_eq!(structures(&fx), retained, "the adopting record is covered");
    assert_eq!(discard_observed(&fx, &a)["outcome"], "discarded", "still A's own outcome; B is adopted, not discarded");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(structures(&fx), 0);
    assert!(fx.restore_directories().is_empty());
    // Once B is concluded, a request for A is no longer recognized, and still
    // discards nothing.
    assert_eq!(discard_observed(&fx, &a)["refusal"], "not_held");
    assert_eq!(discard_observed(&fx, &b)["outcome"], "settled", "B named again is answered as it ended");
    fx.finish();
}

/// C1-R1-F01 (11): while the authority holds uncertain material, no discard
/// removes anything, whatever it names, and no reference is observed.
#[test]
fn uncertain_material_is_never_discarded() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let reference = observed_reference(&fx);
    // The authority as an installation that could not be confirmed leaves
    // it, the directory kept as its material.
    let Held::Prepared(prepared) = std::mem::replace(&mut fx.authority.slot().held, Held::Unavailable) else { panic!("not prepared") };
    let material = fx.restore_directories();
    assert_eq!(discard(&fx, &token)["refusal"], "not_reversible");
    assert_eq!(discard_observed(&fx, &reference)["refusal"], "not_reversible");
    assert_eq!(discard_observed(&fx, &hex(&reference_of(b"another")))["refusal"], "not_reversible");
    let observed = observe(&fx);
    assert_eq!((observed["held"].as_str(), observed["reference"].as_str()), (Some("unavailable"), None), "{observed}");
    assert_eq!(fx.restore_directories(), material, "nothing was removed");
    fx.authority.slot().held = Held::Prepared(prepared);
    assert_eq!(discard(&fx, &token)["outcome"], "discarded");
    fx.finish();
}

/// C1-R1-F01 (10): a discard submitted while an installation of the same
/// preparation is delivered never shares it with the installation, the two
/// deciding under the authority's one lock. The discard is refused admission
/// inside the replacement exclusion, or finds the preparation owned by the
/// installation or adopted and is refused without touching it, or discards
/// it first; an installation that finds the discard accepted is refused,
/// discarding the unused preparation, and installs nothing. Never both, and
/// a discarded stage is never installed.
#[test]
fn a_discard_and_an_installation_never_both_take_one_preparation() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let (mut installed_first, mut discarded_first, mut owned_while_refused) = (0, 0, 0);
    for round in 0..6 {
        let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
        let reference = observed_reference(&fx);
        let (installing, install_gate) = gated(&fx);
        let discard_specification = if round % 2 == 0 {
            json!({ "operation": "restore_discard", "reference": reference })
        } else {
            json!({ "operation": "restore_discard", "token": token })
        };
        let start = Arc::new(std::sync::Barrier::new(2));
        let racer = {
            let (engine, start) = (Arc::clone(&fx.engine), Arc::clone(&start));
            let work = Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned())));
            let submission = fx.engine_submission();
            let bytes = discard_specification.to_string().into_bytes();
            std::thread::spawn(move || {
                start.wait();
                let discarding = match engine.submit_gated(submission, GRANT, work) {
                    Ok(job) => job.id,
                    Err(crate::jobs::AdmissionError::Excluded) => return None,
                    Err(other) => panic!("{other:?}"),
                };
                let gate = waiting_token(&engine, discarding);
                let declared = Declared { bytes: bytes.len(), paths: 0 };
                engine.proceed(discarding, &gate, Some(declared), 0, &bytes, true).unwrap();
                Some(discarding)
            })
        };
        start.wait();
        deliver(&fx, installing, &install_gate, json!({ "operation": "restore_install", "token": token }));
        let discarding = racer.join().unwrap();
        let installed = outcome(&terminal(&fx.engine, installing));
        let discarded = discarding.map(|id| outcome(&terminal(&fx.engine, id)));
        match (installed["outcome"].as_str(), discarded.as_ref().map(|d| d["outcome"].as_str())) {
            (Some("installed"), None) => {
                installed_first += 1;
                assert_eq!(settle(&fx, &token)["outcome"], "settled");
            }
            (Some("installed"), Some(Some("refused"))) => {
                let discarded = discarded.as_ref().unwrap();
                assert_eq!(discarded["refusal"], "not_reversible", "{discarded}");
                installed_first += 1;
                assert_eq!(settle(&fx, &token)["outcome"], "settled");
            }
            (Some("refused"), Some(Some("discarded"))) => {
                assert!(matches!(installed["refusal"].as_str(), Some("not_prepared" | "conflict")), "{installed}");
                discarded_first += 1;
            }
            // The discard ran while the installation owned the preparation,
            // and was refused without touching it; the installation, refused
            // because the discard was accepted, then discarded it as unused.
            (Some("refused"), Some(Some("refused"))) => {
                assert_eq!(installed["refusal"], "conflict", "{installed}");
                let discarded = discarded.as_ref().unwrap();
                assert_eq!(discarded["refusal"], "not_reversible", "{discarded}");
                assert_eq!(discard(&fx, &token)["outcome"], "discarded", "a retry is answered as the installation's refusal ended it");
                owned_while_refused += 1;
            }
            other => panic!("both or neither took the preparation: {other:?} {installed} {discarded:?}"),
        }
        assert_eq!(install(&fx, &token)["refusal"], "not_prepared", "a taken preparation never installs again");
        assert_eq!(fx.engine.exclusion(), Exclusion::None);
        assert_eq!(observe(&fx)["held"], "none");
        assert!(fx.restore_directories().is_empty());
        assert_eq!(structures(&fx), 0);
    }
    eprintln!("RACE installed first {installed_first}, discarded first {discarded_first}, owned while refused {owned_while_refused}");
    fx.finish();
}

/// R1-F05: a Restore directory whose contents cannot be examined fails the
/// examination instead of being taken for residue.
#[test]
fn unexaminable_material_is_never_residue() {
    use std::os::unix::fs::PermissionsExt as _;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: permissions do not bind the superuser");
        return;
    }
    let scratch = Scratch::new();
    let database = scratch.path.join("app.db");
    fs::write(&database, b"db").unwrap();
    let hidden = scratch.subdir(&format!("{DIRECTORY_PREFIX}0001"));
    fs::write(hidden.join(ORIGINAL), b"o").unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    let examined = examine_material(&database);
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
    let error = examined.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
    assert!(hidden.join(ORIGINAL).exists());
}

/// R1-F06: an incomplete checkpoint refuses the stage, and its WAL, which
/// may hold content, is kept.
#[test]
fn an_incomplete_stage_checkpoint_is_refused_and_its_wal_kept() {
    let scratch = Scratch::new();
    let stage = scratch.path.join(STAGE);
    let writer = Connection::open(&stage).unwrap();
    writer.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (x); INSERT INTO t VALUES (1);").unwrap();
    let reader = Connection::open(&stage).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader.query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0)).unwrap();
    writer.execute("INSERT INTO t VALUES (2)", []).unwrap();
    drop(writer);
    let refused = verify_stage(&stage, CURRENT, None, &StopSignal::new(Arc::new(std::sync::atomic::AtomicBool::new(false)))).unwrap_err();
    assert!(refused.contains("checkpoint is incomplete"), "{refused}");
    assert!(with_suffix(&stage, "-wal").exists(), "the WAL is never removed after an incomplete checkpoint");
    reader.execute_batch("COMMIT").unwrap();
    drop(reader);
    let conn = read_only(&stage);
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM t", [], |row| row.get::<_, i64>(0)).unwrap(), 2, "nothing was lost");
}

/// R1-F09: a descriptor that cannot be examined establishes nothing, while
/// one closed meanwhile is no reference.
#[test]
fn descriptor_examination_failures_are_never_taken_for_closure() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let file = scratch.path.join("db");
    fs::write(&file, b"db").unwrap();
    let object = fs::metadata(&file).map(|metadata| (metadata.dev(), metadata.ino())).unwrap();
    let table = scratch.subdir("fd");
    // A descriptor closed meanwhile (a dangling link) refers to nothing.
    symlink(scratch.path.join("gone"), table.join("3")).unwrap();
    assert!(!table_refers(&table, &[object]).unwrap());
    symlink(&file, table.join("4")).unwrap();
    assert!(table_refers(&table, &[object]).unwrap());
    fs::remove_file(table.join("4")).unwrap();
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        let sealed = scratch.subdir("sealed");
        fs::write(sealed.join("inner"), b"x").unwrap();
        symlink(sealed.join("inner"), table.join("5")).unwrap();
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
        let examined = table_refers(&table, &[object]);
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(examined.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        fs::set_permissions(&table, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = table_refers(&table, &[object]);
        fs::set_permissions(&table, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(unreadable.is_err());
    }
    // The actual identities of this process's own open database and
    // sidecars are found through its descriptor table.
    let fx = Fixture::new();
    let objects = database_objects(&fx.database).unwrap();
    assert!(!objects.is_empty(), "the database and its existing sidecars: {objects:?}");
    assert!(table_refers(Path::new("/proc/self/fd"), &objects).unwrap(), "the session's services hold it open");
    fx.finish();
}

/// R1-F08: host retirement that begins while an installation waits for the
/// services to close is observed before anything moves: nothing is
/// replaced, the preparation is discarded and the outcome says so.
#[test]
fn host_retirement_during_closure_moves_nothing() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let before = digest(&fx.database);
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let release = hold_read(&fx);
    let installing = submit(&fx, json!({ "operation": "restore_install", "token": token }));
    eventually("the installation is closing", || fx.engine.exclusion() == Exclusion::Replacing);
    fx.engine.shutdown_within(Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(50));
    drop(release);
    let refused = outcome(&terminal(&fx.engine, installing));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("retiring")), "{refused}");
    assert_eq!(digest(&fx.database), before, "nothing moved");
    assert!(fx.restore_directories().is_empty());
    assert_eq!(examine_material(&fx.database).unwrap(), (Vec::new(), Vec::new()));
    fx.finish();
}

/// R1-F08: services that are not confirmed closed by the drain of the
/// session's retirement leave the installation unavailable at that bound,
/// never later, with nothing moved and new work excluded.
#[test]
fn an_unconfirmed_closure_at_the_retirement_bound_is_unavailable() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let before = digest(&fx.database);
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let release = hold_read(&fx);
    let installing = submit(&fx, json!({ "operation": "restore_install", "token": token }));
    eventually("the installation is closing", || fx.engine.exclusion() == Exclusion::Replacing);
    let began = Instant::now();
    fx.engine.shutdown_within(Duration::from_millis(600));
    let unavailable = outcome(&terminal(&fx.engine, installing));
    let took = began.elapsed();
    assert_eq!(unavailable["outcome"], "unavailable", "{unavailable}");
    assert!(took < Duration::from_millis(600), "ended within the retirement's drain: {took:?}");
    eprintln!("unavailable after {took:?} of a 600 ms retirement");
    assert_eq!(digest(&fx.database), before, "nothing moved");
    assert!(fx.restore_directories().is_empty(), "the unused preparation is discarded");
    assert_eq!(fx.engine.exclusion(), Exclusion::Replacing);
    assert!(fx.authority.excluding());
    drop(release);
    fx.finish();
}

/// R1-F08: retirement that begins after the irreversible replacement, so
/// the installed database's services cannot restart, leaves it installed
/// and verified, the original retained and protected, and new work
/// excluded: the outcome is unavailable, never abandoned or reported ready.
#[test]
fn retirement_after_the_replacement_keeps_the_material_protected() {
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    let engine = Arc::clone(&fx.engine);
    fault::install(&fx.database, Box::new(move || {
        engine.shutdown_within(Duration::from_secs(20));
    }));
    let unavailable = install(&fx, &token);
    fault::clear();
    assert_eq!(unavailable["outcome"], "unavailable", "{unavailable}");
    assert!(unavailable["failure"].as_str().unwrap().contains("installed and verified"), "{unavailable}");
    assert_ne!(meta(&fx.database, GENERATION_KEY).as_deref(), Some(fx.generation.as_str()), "the replacement is in place");
    let (unsettled, _) = examine_material(&fx.database).unwrap();
    assert_eq!(unsettled.len(), 1);
    assert!(unsettled[0].original && unsettled[0].database_present && !unsettled[0].candidate, "{unsettled:?}");
    assert_eq!(fx.engine.exclusion(), Exclusion::Replacing);
    fx.finish();
}

/// R1-F11: large inventories are compared and transformed in bounded steps
/// with complete results.
#[test]
fn large_inventories_are_processed_completely_in_bounded_steps() {
    const OPERATIONS: usize = 3_000;
    const DELIVERIES: usize = 5_000;
    let conn = records_pair();
    for index in 0..OPERATIONS {
        let id = format!("op-{index:05}");
        record(&conn, "main", &id, "executing", &["s-a", "s-b"]);
        record(&conn, "live", &id, "executing", &["s-a", "s-b"]);
    }
    assert_eq!(workspace::compare(&conn, None).unwrap(), Ok(()));

    // A directory workspace holding every private directory and slot the
    // stage names, visited one entry at a time.
    let reserved = Scratch::new();
    for index in 0..OPERATIONS {
        fs::create_dir(reserved.path.join(format!("op-op-{index:05}"))).unwrap();
    }
    for name in ["s-a", "s-b", crate::recovery::job::WORKSPACE_MARKER] {
        fs::create_dir(reserved.path.join(name)).unwrap();
    }
    let directory = cap_std::fs::Dir::open_ambient_dir(&reserved.path, cap_std::ambient_authority()).unwrap();
    let started = Instant::now();
    assert_eq!(workspace::compare(&conn, Some(&directory)).unwrap(), Ok(()));
    eprintln!("WORKSPACE {} entries compared in {:?}", OPERATIONS + 2, started.elapsed());
    // The first unknown entry by name is reported, whatever the directory's order.
    for name in ["zz-stray", "aa-stray", "m-stray"] {
        fs::create_dir(reserved.path.join(name)).unwrap();
    }
    assert_eq!(workspace::compare(&conn, Some(&directory)).unwrap(), Err(Incompatible::Unknown("aa-stray".into())));
    for name in ["zz-stray", "aa-stray", "m-stray"] {
        fs::remove_dir(reserved.path.join(name)).unwrap();
    }
    // A stage-only operation whose retained original is not held.
    record(&conn, "main", "op-99999", "executing", &["s-gone"]);
    fs::create_dir(reserved.path.join("op-op-99999")).unwrap();
    assert_eq!(workspace::compare(&conn, Some(&directory)).unwrap(), Err(Incompatible::RetainedMissing("op-99999".into())));
    fs::create_dir(reserved.path.join("s-gone")).unwrap();
    assert_eq!(workspace::compare(&conn, Some(&directory)).unwrap(), Ok(()));
    conn.execute_batch("DELETE FROM main.native_operation_items WHERE operation_id = 'op-99999'; DELETE FROM main.native_operations WHERE operation_id = 'op-99999';").unwrap();

    let last = format!("op-{:05}", OPERATIONS - 1);
    conn.execute("UPDATE main.native_operation_items SET retained_slot = 's-c' WHERE operation_id = ?1 AND ordinal = 1", [&last]).unwrap();
    assert_eq!(workspace::compare(&conn, None).unwrap(), Err(Incompatible::Omitted(last)));

    let scratch = Scratch::new();
    let database = scratch.path.join("app.db");
    initialize::initialize(&database, &migrations(), Creation::Authorized, Installation::Authorized).unwrap();
    seed(&database);
    let conn = connection(&database);
    let at = "2026-01-01T00:00:00.000Z";
    conn.execute_batch("BEGIN").unwrap();
    let unchanged = notifications::fingerprint(Some("2027-01-01"), None, "09:00", &notifications::zone_name()).unwrap();
    for index in 0..DELIVERIES {
        // Alternately the unchanged schedule of release 2 and a changed one
        // of release 1, each delivery of an occurrence of its own.
        let event = format!("bulk-e-{index:06}");
        let (release, fingerprint) = if index % 2 == 0 { (2, unchanged.clone()) } else { (1, "a".repeat(64)) };
        conn.execute(
            "INSERT INTO release_notification_occurrences (event_id, release_id, occurrence_key, reason, schedule_fingerprint, due_at, payload_json, created_at)
             VALUES (?1, ?2, ?1, 'release.scheduled', ?3, ?4, '{}', ?4)",
            params![event, release, fingerprint, at],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO release_notification_deliveries
                 (delivery_id, event_id, channel, destination_identity, activation_generation, state, next_attempt_at, created_at, updated_at)
             VALUES (?1, ?2, 'email', ?3, 1, 'pending', ?4, ?4, ?4)",
            params![format!("bulk-{index:06}"), event, "b".repeat(64), at],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let stored = notifications::stored_bytes(&conn).unwrap();
    let disabled = notifications::disable(&conn, at, &notifications::zone_name(), stored).unwrap();
    conn.execute_batch("COMMIT").unwrap();
    assert_eq!(disabled, notifications::Disabled { disabled: true, cancelled: DELIVERIES + 4 });
    let count = |reason: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM release_notification_deliveries WHERE delivery_id LIKE 'bulk-%' AND state = 'cancelled' AND failure_code = ?1",
            [reason],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!((count("notifications_disabled"), count("schedule_changed")), ((DELIVERIES / 2) as i64, (DELIVERIES / 2) as i64));
    assert_eq!(scalar(&database, "SELECT COUNT(*) FROM release_notification_deliveries WHERE state IN ('pending', 'sending')"), 0);
}

// ---- Stored values (C1-R1-F02) ----

/// An application database the native initializer created, with `seed`'s
/// content and, when given, `settings` stored as the release notification
/// settings document in place of the seed's.
fn notification_database(settings: Option<&str>) -> (Scratch, PathBuf) {
    let scratch = Scratch::new();
    let database = scratch.path.join("app.db");
    initialize::initialize(&database, &migrations(), Creation::Authorized, Installation::Authorized).unwrap();
    seed(&database);
    if let Some(settings) = settings {
        connection(&database).execute("UPDATE app_meta SET value = ?2 WHERE key = ?1", params![notifications::SETTINGS_KEY, settings]).unwrap();
    }
    (scratch, database)
}

/// The seed's enabled settings as compact text with `extra` (raw JSON text
/// of members) appended inside the document.
fn seed_with(extra: &str) -> String {
    let compact = seed_settings().to_string();
    format!("{}{extra}}}", &compact[..compact.len() - 1])
}

/// Stored documents of every kind a supported Backup can hold: current and
/// historical, with whitespace, legacy members, superseded duplicates,
/// escapes, every validation edge, malformed text, and large, deep and wide
/// values.
fn settings_corpus() -> Vec<(&'static str, String)> {
    let seed = seed_settings();
    let pretty = serde_json::to_string_pretty(&seed).unwrap();
    let with = |change: &dyn Fn(&mut Value)| {
        let mut document = seed.clone();
        change(&mut document);
        document.to_string()
    };
    let deep = |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
    let control_email = format!("{}@{}", "\\u0001".repeat(126), "\\u0001".repeat(127));
    vec![
        ("current", seed.to_string()),
        ("pretty with whitespace", format!("\n\t {pretty} \r\n")),
        ("disabled", with(&|d| d["enabled"] = json!(false))),
        ("legacy members", seed_with(r#","legacyWebhookUrl":"https://example.invalid/hook","theme":{"dark":true,"accents":[1,2,3]},"notes":null"#)),
        ("superseded duplicate", seed_with(r#","enabled":false,"enabled":true,"dateOnlyTime":"25:00","dateOnlyTime":"07:30""#)),
        ("escaped keys and values", seed_with(r#","\u0065nabled":true,"date\u004fnlyTime":"0\u0038:15""#)),
        ("version 1.0", with(&|d| d["version"] = json!(1.0))),
        ("version text", with(&|d| d["version"] = json!("1"))),
        ("version 2", with(&|d| d["version"] = json!(2))),
        ("no version", with(&|d| drop(d.as_object_mut().unwrap().remove("version")))),
        ("email trimmed", with(&|d| d["emailRecipient"] = json!("\u{a0}\t a@b.example \u{3000}\u{feff}"))),
        ("email blank", with(&|d| d["emailRecipient"] = json!("   "))),
        ("email of control characters", seed_with(&format!(r#","emailRecipient":"{control_email}""#))),
        ("email too long", with(&|d| d["emailRecipient"] = json!(format!("{}@b", "a".repeat(253))))),
        ("email interior space", with(&|d| d["emailRecipient"] = json!("a b@c"))),
        ("email number", with(&|d| d["emailRecipient"] = json!(5))),
        ("email padded", with(&|d| d["emailRecipient"] = json!(format!("{}a@b.example{}", " ".repeat(200_000), "\n".repeat(200_000))))),
        ("channels duplicate", with(&|d| d["enabledChannels"] = json!(["ntfy", "ntfy"]))),
        ("channels unknown", with(&|d| d["enabledChannels"] = json!(["ntfy", "pager"]))),
        ("channels escaped", seed_with(r#","enabledChannels":["\u006etfy","email"]"#)),
        ("channels object", with(&|d| d["enabledChannels"] = json!({ "ntfy": true }))),
        ("enabled without channels", with(&|d| d["enabledChannels"] = json!([]))),
        ("minutes as text", with(&|d| d["advance"] = json!({ "enabled": true, "leadMinutes": "1440" }))),
        ("minutes not canonical", with(&|d| d["advance"] = json!({ "enabled": true, "leadMinutes": "01440" }))),
        ("minutes fractional", with(&|d| d["overdue"] = json!({ "enabled": true, "graceMinutes": 60.5 }))),
        ("minutes exponent", seed_with(r#","overdue":{"enabled":true,"graceMinutes":6e1}"#)),
        ("grace zero", with(&|d| d["overdue"] = json!({ "enabled": true, "graceMinutes": 0 }))),
        ("repeat without overdue", with(&|d| {
            d["overdue"] = json!({ "enabled": false, "graceMinutes": 60 });
            d["overdueRepeat"] = json!({ "enabled": true, "intervalMinutes": 60 });
        })),
        ("time 24:00", with(&|d| d["dateOnlyTime"] = json!("24:00"))),
        ("activation instant invalid", with(&|d| d["activation"]["activatedAt"] = json!("2026-02-30T00:00:00.000Z"))),
        ("activation fraction too long", with(&|d| d["activation"]["activatedAt"] = json!("2026-01-01T00:00:00.0000Z"))),
        ("activation generation without instant", with(&|d| d["activation"]["channels"]["email"]["generation"] = json!(2))),
        ("activation generation 1.0", seed_with(r#","activation":{"activatedAt":null,"channels":{"email":{"generation":0,"activatedAt":null},"ntfy":{"generation":1.0,"activatedAt":"2026-01-01T00:00:00Z"},"gotify":{"generation":0,"activatedAt":null},"webhook":{"generation":0,"activatedAt":null}}}"#)),
        ("activation missing channel", with(&|d| drop(d["activation"]["channels"].as_object_mut().unwrap().remove("webhook")))),
        ("malformed", "{ not json".to_owned()),
        ("trailing text", format!("{} x", seed)),
        ("lone surrogate", seed_with(r#","legacy":"\ud800""#)),
        ("root array", "[1]".to_owned()),
        ("root text", "\"settings\"".to_owned()),
        ("empty", String::new()),
        ("deep legacy value", seed_with(&format!(r#","legacy":{}"#, deep(120)))),
        ("too deep", seed_with(&format!(r#","legacy":{}"#, deep(200)))),
        ("wide legacy object", seed_with(&format!(r#","legacy":{{{}}}"#, (0..100_000).map(|i| format!("\"k{i}\":{i}")).collect::<Vec<_>>().join(",")))),
        ("wide legacy array", seed_with(&format!(r#","legacy":[{}]"#, vec!["0"; 300_000].join(",")))),
        ("large escaped legacy string", seed_with(&format!(r#","legacy":"{}""#, "\\u00e9\\n".repeat(300_000)))),
        ("large escaped superseded member", seed_with(&format!(r#","enabled":"{}","enabled":true"#, "\\\"".repeat(400_000)))),
    ]
}

/// The in-place reading normalizes every stored document exactly as the
/// generic-tree reading it replaced: the same settings, so the same
/// document written back and the same classification.
#[test]
fn notification_normalization_matches_the_generic_tree_reading() {
    let corpus = settings_corpus();
    for (name, document) in &corpus {
        let read = notifications::normalize(Some(document));
        assert_eq!(read, notifications::tree::normalize(Some(document)), "{name}");
        assert_eq!(notifications::tree::document(&read), notifications::tree::document(&notifications::tree::normalize(Some(document))), "{name}");
    }
    let named = |name: &str| corpus.iter().find(|(entry, _)| *entry == name).map(|(_, document)| notifications::normalize(Some(document))).unwrap();
    let defaults = notifications::normalize(None);
    assert!(named("current").enabled && named("pretty with whitespace") == named("current"));
    assert_eq!(named("legacy members"), named("current"), "legacy members are ignored, never refused");
    let superseded = named("superseded duplicate");
    assert!(superseded.enabled && superseded.date_only_time == "07:30", "the last member counts");
    assert_eq!(named("escaped keys and values").date_only_time, "08:15");
    assert_eq!(named("email trimmed").email.as_deref(), Some("a@b.example"));
    assert_eq!(named("email padded").email.as_deref(), Some("a@b.example"));
    assert_eq!(named("email of control characters").email.map(|email| email.encode_utf16().count()), Some(254));
    assert_eq!(named("channels escaped").channels, vec!["email", "ntfy"]);
    assert_eq!(named("version 1.0"), named("current"));
    for name in ["version text", "version 2", "email too long", "channels duplicate", "grace zero", "malformed", "lone surrogate", "too deep", "root array"] {
        assert_eq!(named(name), defaults, "{name}");
    }
    for name in ["deep legacy value", "wide legacy object", "wide legacy array", "large escaped legacy string", "large escaped superseded member"] {
        assert_eq!(named(name), named("current"), "{name}");
    }
}

/// The notification part of a preparation holds, besides SQLite's own copy
/// of the stored document, at most three bytes per stored byte and the
/// fixed working set, whatever the document holds: the corpus's large,
/// deep, wide and escaped documents, and every bounded value at its limit
/// (an email of 254 escaped UTF-16 units, a 128-byte zone, full batches).
/// The document written back, or left as it was, is the tree reading's.
#[test]
fn the_notification_working_set_stays_within_its_reservation() {
    let zone = format!("Etc/{}", "z".repeat(crate::restore::MAX_ZONE_BYTES - 4));
    let at = "2026-12-20T00:00:00.000Z";
    for (name, document) in settings_corpus() {
        let (_scratch, database) = notification_database(Some(&document));
        let conn = connection(&database);
        if name == "email of control characters" {
            // Full batches beside the longest email: 150 unsent deliveries.
            for index in 0..150 {
                conn.execute(
                    "INSERT INTO release_notification_occurrences (event_id, release_id, occurrence_key, reason, schedule_fingerprint, due_at, payload_json, created_at)
                     VALUES (?1, 2, ?1, 'release.scheduled', ?2, ?3, '{}', ?3)",
                    params![format!("w-{index}"), "c".repeat(64), at],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO release_notification_deliveries
                         (delivery_id, event_id, channel, destination_identity, activation_generation, state, next_attempt_at, created_at, updated_at)
                     VALUES (?1, ?1, 'webhook', ?2, 1, 'pending', ?3, ?3, ?3)",
                    params![format!("w-{index}"), "b".repeat(64), at],
                )
                .unwrap();
            }
        }
        conn.execute_batch("BEGIN").unwrap();
        let stored = notifications::stored_bytes(&conn).unwrap();
        assert_eq!(stored, document.len() as u64, "{name}");
        let (disabled, peak) = measure_charged(|| notifications::disable(&conn, at, &zone, stored).unwrap());
        conn.execute_batch("COMMIT").unwrap();
        let rust = notifications::demand(stored) - stored;
        eprintln!("NOTIFY {name}: stored {stored} bytes, Rust peak {peak} of {rust} (demand {})", notifications::demand(stored));
        assert!(peak <= rust, "{name}: {peak} > {rust}");
        let mut expected = notifications::tree::normalize(Some(&document));
        assert_eq!(disabled.disabled, expected.enabled, "{name}");
        let kept = meta(&database, notifications::SETTINGS_KEY).unwrap();
        if expected.enabled {
            expected.enabled = false;
            assert_eq!(kept, notifications::tree::document(&expected), "{name}");
        } else {
            assert_eq!(kept, document, "{name}: a document that is not enabled is left exactly as it was");
        }
        assert_eq!(scalar(&database, "SELECT COUNT(*) FROM release_notification_deliveries WHERE state IN ('pending', 'sending')"), 0);
        conn.close().unwrap();
    }
}

/// A stored document longer than its coverage is refused before it is read:
/// nothing proportional to it is allocated, and nothing is changed.
#[test]
fn a_settings_document_beyond_its_coverage_is_refused_before_it_is_read() {
    let document = seed_with(&format!(r#","legacy":"{}""#, "x".repeat(8 << 20)));
    let (_scratch, database) = notification_database(Some(&document));
    let conn = connection(&database);
    let stored = notifications::stored_bytes(&conn).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let (refused, peak) = measure_charged(|| notifications::disable(&conn, "2026-12-20T00:00:00.000Z", "UTC", stored - 1));
    conn.execute_batch("ROLLBACK").unwrap();
    let error = refused.unwrap_err();
    assert!(error.to_string().contains("longer than the preparation reserved"), "{error}");
    eprintln!("REFUSED stored {stored} bytes covered {} with a Rust peak of {peak}", stored - 1);
    assert!(peak < 64 << 10, "{peak}");
    assert_eq!(meta(&database, notifications::SETTINGS_KEY).unwrap(), document);
    conn.close().unwrap();
}

/// Oversized record values, as a historical or altered Backup may hold them
/// regardless of the current schema's limits, are classified without being
/// read: a fingerprint, date, time or status that cannot match is known by
/// its length; the working set does not grow with them; the reasons are the
/// application's.
#[test]
fn oversized_notification_record_values_are_classified_without_being_read() {
    let big = 8 << 20;
    let (_scratch, database) = notification_database(None);
    let conn = connection(&database);
    let at = "2026-01-01T00:00:00.000Z";
    conn.execute_batch("PRAGMA ignore_check_constraints = ON").unwrap();
    conn.execute_batch(
        "INSERT INTO releases (id, project_id, title, planned_date) VALUES (20, 7, 'long date', '2027-01-01');
         INSERT INTO releases (id, project_id, title, planned_date, planned_time) VALUES (21, 7, 'long time', '2027-01-01', '09:00');
         INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (8, 'q', '8-q', 'tbd', 'images', '8-q');
         INSERT INTO releases (id, project_id, title, planned_date) VALUES (22, 8, 'long status', '2027-01-01');",
    )
    .unwrap();
    conn.execute("UPDATE releases SET planned_date = ?1 WHERE id = 20", [format!("2027-01-01{}", "0".repeat(big))]).unwrap();
    conn.execute("UPDATE releases SET planned_time = ?1 WHERE id = 21", [format!("09:00{}", " ".repeat(big))]).unwrap();
    conn.execute("UPDATE projects SET status = ?1 WHERE id = 8", [format!("archived{}", "d".repeat(big))]).unwrap();
    let current = notifications::fingerprint(Some("2027-01-01"), None, "09:00", "UTC").unwrap();
    let rows = [
        // A fingerprint far longer than any computed one, on a kept schedule.
        ("o-long", 2, format!("{current}{}", "f".repeat(big))),
        ("o-date", 20, current.clone()),
        ("o-time", 21, current.clone()),
        ("o-status", 22, current.clone()),
    ];
    for (event, release, fingerprint) in &rows {
        conn.execute(
            "INSERT INTO release_notification_occurrences (event_id, release_id, occurrence_key, reason, schedule_fingerprint, due_at, payload_json, created_at)
             VALUES (?1, ?2, ?1, 'release.scheduled', ?3, ?4, '{}', ?4)",
            params![event, release, fingerprint, at],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO release_notification_deliveries
                 (delivery_id, event_id, channel, destination_identity, activation_generation, state, next_attempt_at, created_at, updated_at)
             VALUES (?1, ?1, 'gotify', ?2, 1, 'pending', ?3, ?3, ?3)",
            params![event, "b".repeat(64), at],
        )
        .unwrap();
    }
    // The same fingerprint as a BLOB never equals the text one.
    conn.execute("UPDATE release_notification_occurrences SET schedule_fingerprint = CAST(?1 AS BLOB) WHERE event_id = 'e2'", [&current]).unwrap();
    conn.execute_batch("PRAGMA ignore_check_constraints = OFF").unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let stored = notifications::stored_bytes(&conn).unwrap();
    let (disabled, peak) = measure_charged(|| notifications::disable(&conn, at, "UTC", stored).unwrap());
    conn.execute_batch("COMMIT").unwrap();
    eprintln!("OVERSIZED values of {big} bytes classified with a Rust peak of {peak}");
    assert!(peak <= notifications::demand(stored) - stored, "{peak}");
    assert!(peak < 1 << 20, "the working set does not grow with the values: {peak}");
    assert_eq!(disabled.cancelled, 8);
    let reasons = deliveries(&database);
    for (delivery, reason) in [("o-long", "schedule_changed"), ("o-date", "schedule_changed"), ("o-time", "schedule_changed"), ("o-status", "notifications_disabled"), ("d3", "schedule_changed")] {
        assert_eq!(reasons[delivery], ("cancelled".to_owned(), Some(reason.to_owned())), "{delivery}");
    }
    conn.close().unwrap();
}

/// The comparison's byte bounds name exactly the columns of the native
/// records the native initializer creates, and the operation and item
/// columns compared.
#[test]
fn the_comparison_bounds_name_every_native_record_column() {
    let fx = Fixture::new();
    let conn = connection(&fx.database);
    for (table, bounds) in [("native_operations", &workspace::OPERATION_BOUNDS[..]), ("native_operation_items", &workspace::ITEM_BOUNDS[..])] {
        let columns: BTreeSet<String> = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let bounded: BTreeSet<String> = bounds.iter().map(|(column, _)| (*column).to_owned()).collect();
        assert_eq!(columns, bounded, "{table}");
    }
    drop(conn);
    fx.finish();
}

/// Every compared column of both records holds a value of the most bytes
/// the native schema admits for it, `fill` repeated (`operation_id` kept,
/// so that the items stay the operation's).
fn maximal(conn: &Connection, schema: &str, fill: &str) {
    for (table, bounds) in [("native_operations", &workspace::OPERATION_BOUNDS[..]), ("native_operation_items", &workspace::ITEM_BOUNDS[..])] {
        for (column, bytes) in bounds.iter().filter(|(column, _)| *column != "operation_id") {
            let value = fill.repeat(usize::try_from(*bytes).unwrap() / fill.len());
            conn.execute(&format!("UPDATE {schema}.{table} SET {column} = ?1"), [value]).unwrap();
        }
    }
}

/// Records are compared exactly, as stored, and by SQLite: identical values
/// of every length the native schema admits are identical, and a difference
/// in any byte, in the storage class (TEXT against BLOB) or between NULL and
/// empty text is a difference. The working set does not grow with the
/// values, the reported identifier is bounded, a retention slot longer than
/// any directory entry's name is missing, and a record longer than the
/// native schema admits is refused before anything is compared.
#[test]
fn a_comparison_stays_within_its_working_set() {
    let context = "r".repeat(65536);
    let path = "\u{1D11E}".repeat(4096);
    let entries = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<String>>();
    let measured = |conn: &Connection, workspace: Option<&BTreeSet<String>>| {
        let (result, peak) = measure_charged(|| workspace::compare(conn, workspace.map(|entries| entries as &dyn workspace::Entries)).unwrap());
        eprintln!("COMPARE {result:?}: Rust peak {peak} of {}", workspace::COMPARISON_BYTES);
        assert!(peak <= workspace::COMPARISON_BYTES - workspace::COMPARED_BYTES, "{peak}");
        result
    };
    let pair = || {
        let conn = records_pair();
        for schema in ["main", "live"] {
            record(&conn, schema, "a", "executing", &["slot-1", "slot-2"]);
            conn.execute(&format!("UPDATE {schema}.native_operations SET registration_context = ?1, legacy = ?2, label = ''"), [&context, &context[..2048]])
                .unwrap();
            conn.execute(&format!("UPDATE {schema}.native_operation_items SET detail = ?1, path = ?2, source_path = ?2"), [&context[..1024], &path]).unwrap();
        }
        conn
    };
    let workspace = entries(&["op-a", "slot-1", "slot-2"]);
    assert_eq!(measured(&pair(), Some(&workspace)), Ok(()), "identical large values are identical");
    let widest = records_pair();
    for schema in ["main", "live"] {
        record(&widest, schema, &"a".repeat(32), "executing", &["slot-1", "slot-2"]);
        maximal(&widest, schema, "\u{1D11E}");
    }
    assert_eq!(measured(&widest, None), Ok(()), "records of the most the schema admits are identical");

    let last_byte = pair();
    last_byte.execute("UPDATE main.native_operation_items SET detail = ?1 WHERE ordinal = 1", [format!("{}s", &context[..1023])]).unwrap();
    assert_eq!(measured(&last_byte, None), Err(Incompatible::Omitted("a".into())));
    let blob = pair();
    blob.execute("UPDATE main.native_operations SET registration_context = CAST(registration_context AS BLOB)", []).unwrap();
    assert_eq!(measured(&blob, None), Err(Incompatible::Omitted("a".into())), "TEXT and BLOB of the same bytes differ");
    let null = pair();
    null.execute("UPDATE main.native_operations SET label = NULL", []).unwrap();
    assert_eq!(measured(&null, None), Err(Incompatible::Omitted("a".into())), "NULL and empty text differ");
    let fewer = pair();
    fewer.execute("DELETE FROM main.native_operation_items WHERE ordinal = 1", []).unwrap();
    assert_eq!(measured(&fewer, None), Err(Incompatible::Omitted("a".into())));

    // A live operation with an identifier far longer than any recorded one
    // (its record within the bytes the schema admits a record).
    let long = records_pair();
    let id = format!("z{}", "9".repeat(40_000));
    record(&long, "live", &id, "executing", &[]);
    assert_eq!(measured(&long, None), Err(Incompatible::Omitted(id[..256].to_owned())));

    // A record longer than the schema admits, in either database, is never
    // compared: the comparison is refused for its coverage, nothing read.
    for (schema, table, column, bytes) in [
        ("main", "native_operations", "registration_context", workspace::OPERATION_ROW_BYTES),
        ("live", "native_operations", "label", workspace::OPERATION_ROW_BYTES),
        ("main", "native_operation_items", "detail", workspace::ITEM_ROW_BYTES),
        ("live", "native_operation_items", "path", workspace::ITEM_ROW_BYTES),
    ] {
        let oversized = pair();
        oversized.execute(&format!("UPDATE {schema}.{table} SET {column} = ?1"), ["o".repeat(usize::try_from(bytes).unwrap())]).unwrap();
        let (result, peak) = measure_charged(|| workspace::compare(&oversized, Some(&workspace)));
        eprintln!("COMPARE oversized {schema}.{table}.{column}: Rust peak {peak}");
        match result {
            Err(rusqlite::Error::SqliteFailure(e, Some(_))) => assert_eq!(e.code, rusqlite::ErrorCode::TooBig),
            other => panic!("{schema}.{table}.{column}: {other:?}"),
        }
        assert!(peak <= workspace::COMPARISON_BYTES - workspace::COMPARED_BYTES, "{peak}");
    }

    // A stage-only operation whose retention slot no entry can be named.
    let slot = records_pair();
    let named = "n".repeat(256);
    record(&slot, "main", "b", "executing", &[&named]);
    assert_eq!(measured(&slot, Some(&entries(&["op-b", &named]))), Err(Incompatible::RetainedMissing("b".into())));
    let plain = records_pair();
    record(&plain, "main", "b", "executing", &[&named[..255]]);
    assert_eq!(measured(&plain, Some(&entries(&["op-b", &named[..255]]))), Ok(()));
}

/// A preparation whose stored settings document the ledger could never
/// cover fails for its capacity before the document is read: the stage is
/// discarded, every reservation released, the live installation unchanged,
/// and Restore stays available.
#[test]
fn a_preparation_whose_settings_can_never_be_covered_fails_for_its_capacity() {
    let fx = Fixture::new();
    let capacity = fx.engine.resources().capacities().get(Resource::Structures);
    let ordinary = capacity.total.bytes - capacity.protected.bytes;
    let length = usize::try_from(ordinary / 4).unwrap() + 4096;
    eprintln!("CAPACITY ordinary Structures {ordinary} bytes; stored document {length} bytes");
    assert!(length < 160 << 20, "the fixture's ordinary Structures capacity is {ordinary} bytes");
    let document = seed_with(&format!(r#","legacy":"{}""#, "x".repeat(length)));
    let backup = fx.derived("creatorcrate-2026-03-01T000000Z.sqlite", |conn| {
        conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", params![notifications::SETTINGS_KEY, document]).unwrap();
    });
    let before = digest(&fx.database);
    let failed = prepare(&fx, &backup);
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert!(failed["failure"].as_str().unwrap().contains("can never be reserved"), "{failed}");
    assert!(fx.restore_directories().is_empty());
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert_eq!(digest(&fx.database), before);
    assert_eq!(observe(&fx)["held"], "none");
    let ordinary_backup = fx.backup();
    let [_, installed, settled] = restore(&fx, &ordinary_backup);
    assert_eq!((installed["outcome"].as_str(), settled["outcome"].as_str()), (Some("installed"), Some("settled")));
    fx.finish();
}

// ---- C2-R1-F01: the settings coverage beside what the preparation holds ----

/// What a preparation holds of `Structures` while it waits for its settings
/// coverage: its structure with the comparison coverage, and its record's
/// retained coverage, as `Restoring::begin` reserves them.
fn preparation_holding(fx: &Fixture) -> u64 {
    Restoring::structure_bytes(&fx.database) + workspace::COMPARISON_BYTES + Restoring::retained_bytes(&fx.database)
}

/// The fixture's ordinary `Structures` capacity, as configured.
fn ordinary_structures(fx: &Fixture) -> u64 {
    let capacity = fx.engine.resources().capacities().get(Resource::Structures);
    capacity.total.bytes - capacity.protected.bytes
}

/// The longest stored settings document whose coverage fits beside what a
/// preparation holds.
fn longest_coverable(fx: &Fixture) -> u64 {
    (ordinary_structures(fx) - preparation_holding(fx) - notifications::demand(0)) / 4
}

/// A managed Backup `name` whose stored settings document is exactly
/// `stored` bytes long.
fn with_settings(fx: &Fixture, name: &str, stored: u64) -> String {
    let base = u64::try_from(seed_with(r#","legacy":"""#).len()).unwrap();
    let document = seed_with(&format!(r#","legacy":"{}""#, "x".repeat(usize::try_from(stored - base).unwrap())));
    assert_eq!(u64::try_from(document.len()).unwrap(), stored);
    fx.derived(name, |conn| {
        conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", params![notifications::SETTINGS_KEY, document]).unwrap();
    })
}

/// C2-R1-F01: in the formerly defective interval, where the settings
/// coverage fits the ordinary capacity on its own but never beside the
/// preparation's own `Structures`, the preparation fails for its capacity
/// without waiting, its stage discarded and every reservation released. At
/// the exact boundary the combined demand fits and the Restore proceeds, and
/// later work progresses.
#[test]
fn settings_coverage_is_judged_beside_what_the_preparation_holds() {
    let fx = Fixture::new();
    let ordinary = ordinary_structures(&fx);
    let holding = preparation_holding(&fx);
    let fitting = longest_coverable(&fx);
    let beyond = fitting + 1;
    let (fits, exceeds) = (notifications::demand(fitting), notifications::demand(beyond));
    eprintln!(
        "F01 ordinary Structures {ordinary}; preparation holds {holding}; boundary document {fitting} bytes: demand {fits}, combined {}; \
         defective document {beyond} bytes: demand {exceeds}, combined {}",
        holding + fits,
        holding + exceeds
    );
    assert!(holding + fits <= ordinary && holding + exceeds > ordinary, "the boundary");
    assert!(exceeds <= ordinary, "the coverage fits the ordinary capacity on its own");
    assert_eq!(fx.engine.resources().check(Class::Ordinary, &[(Resource::Structures, Need::new(0, exceeds))]), Ok(()), "and could be reserved now");

    let defective = with_settings(&fx, "creatorcrate-2026-04-01T000000Z.sqlite", beyond);
    let selected = digest(&fx.backups().join(&defective));
    let before = digest(&fx.database);
    let started = Instant::now();
    let failed = prepare(&fx, &defective);
    let elapsed = started.elapsed();
    eprintln!("F01 defective interval: {failed} after {elapsed:?}");
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert!(failed["failure"].as_str().unwrap().contains("can never be reserved"), "{failed}");
    assert!(elapsed < WAIT, "{elapsed:?}");
    assert!(fx.restore_directories().is_empty(), "the stage is discarded");
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert_eq!(digest(&fx.database), before);
    assert_eq!(digest(&fx.backups().join(&defective)), selected);
    assert_eq!(observe(&fx)["held"], "none");

    let boundary = with_settings(&fx, "creatorcrate-2026-04-02T000000Z.sqlite", fitting);
    let [prepared, installed, settled] = restore(&fx, &boundary);
    eprintln!("F01 boundary: {prepared}");
    assert_eq!((installed["outcome"].as_str(), settled["outcome"].as_str()), (Some("installed"), Some("settled")));
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    let later = fx.backup();
    assert_eq!(prepare(&fx, &later)["outcome"], "prepared", "a later eligible Restore proceeds");
    assert_eq!(discard_observed(&fx, &observed_reference(&fx))["outcome"], "discarded");
    fx.finish();
}

/// C2-R1-F01: a combined demand that only contention keeps short waits, is
/// never refused for it, and proceeds once the contention is released.
#[test]
fn settings_coverage_waits_out_contention_and_proceeds() {
    let fx = Fixture::new();
    let holding = preparation_holding(&fx);
    let fitting = longest_coverable(&fx);
    let backup = with_settings(&fx, "creatorcrate-2026-04-03T000000Z.sqlite", fitting);
    // One byte more than the boundary leaves, kept by another holder: the
    // combined demand fits the capacity, but not while it is held.
    let left = ordinary_structures(&fx) - holding - notifications::demand(fitting);
    let kept = left + 1;
    let contention = fx.engine.resources().reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, kept))]).unwrap();
    let id = submit(&fx, json!({ "operation": "restore_prepare", "filename": backup }));
    eventually("the preparation waits for its settings coverage", || fx.engine.eligible(id).is_some() && !fx.restore_directories().is_empty());
    std::thread::sleep(Duration::from_millis(250));
    assert!(fx.engine.eligible(id).is_some(), "it keeps waiting while the contention lasts");
    assert_eq!(structures(&fx), holding + kept);
    assert_eq!(fx.engine.resources().in_use(Resource::StagedValidations), Need::default(), "no unit is held while waiting");
    eprintln!("F01 contention: {kept} bytes kept by another holder; waiting with {} of Structures in use", structures(&fx));
    drop(contention);
    let prepared = outcome(&terminal(&fx.engine, id));
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let token = prepared["token"].as_str().unwrap().to_owned();
    assert_eq!(install(&fx, &token)["outcome"], "installed");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    fx.backup();
    fx.finish();
}

// ---- C2-R1-F02 and F03: metadata within its representation ----

/// C2-R1-F02: a staged identity of any other storage class or form, an
/// oversized one included, refuses preparation as malformed. It is never
/// taken for absent, never repaired, and nothing outside the private stage
/// changes: the live database, the selected Backup and the authentication
/// storage beside them.
#[test]
fn a_staged_identity_is_examined_within_its_representation() {
    use rusqlite::types::Value as Stored;
    let fx = Fixture::new();
    let authentication = fx.scratch.subdir("authentication");
    fs::write(authentication.join("authentication.db"), b"authentication storage").unwrap();
    let sentinel = digest(&authentication.join("authentication.db"));
    let huge = 8usize << 20;
    let cases = [
        ("blob", Stored::Blob(CURRENT.as_bytes().to_vec())),
        ("uppercase", Stored::Text(CURRENT.to_uppercase())),
        ("one digit longer", Stored::Text(format!("{CURRENT}0"))),
        ("twice the identity", Stored::Text(CURRENT.repeat(2))),
        ("oversized text", Stored::Text("0".repeat(huge))),
        ("oversized blob", Stored::Blob(vec![0; huge])),
    ];
    for (index, (name, value)) in cases.into_iter().enumerate() {
        let backup = fx.derived(&format!("creatorcrate-2026-05-0{}T000000Z.sqlite", index + 1), |conn| {
            conn.execute("UPDATE app_meta SET value = ?2 WHERE key = ?1", params![IDENTITY_KEY, value]).unwrap();
        });
        let (selected, before) = (digest(&fx.backups().join(&backup)), digest(&fx.database));
        let refused = prepare(&fx, &backup);
        assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("malformed_identity")), "{name}: {refused}");
        assert!(fx.restore_directories().is_empty(), "{name}: the private stage is discarded");
        assert_eq!(digest(&fx.backups().join(&backup)), selected, "{name}");
        assert_eq!(digest(&fx.database), before, "{name}");
        assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(CURRENT), "{name}");
        assert_eq!(digest(&authentication.join("authentication.db")), sentinel, "{name}");
        for resource in [Resource::Structures, Resource::StagedValidations] {
            assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{name}: {resource:?}");
        }
        assert_eq!(observe(&fx)["held"], "none", "{name}");
        fs::remove_file(fx.backups().join(&backup)).unwrap();
    }
    assert_eq!(fs::read_dir(&authentication).unwrap().count(), 1);
    let ordinary = fx.backup();
    let [prepared, _, settled] = restore(&fx, &ordinary);
    assert_eq!((prepared["identity"].as_str(), settled["outcome"].as_str()), (Some("carried"), Some("settled")), "{prepared}");
    assert_eq!(meta(&fx.database, IDENTITY_KEY).as_deref(), Some(CURRENT), "the valid identity is carried unchanged");
    fx.finish();
}

/// The live database's file and write-ahead log, as stored.
fn live_files(path: &Path) -> (String, Option<String>) {
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    (digest(path), wal.exists().then(|| digest(&wal)))
}

/// C2-R1-F03: the live generation and workspace token are relied on only in
/// their representations. Any other value fails or refuses the preparation,
/// and refuses an installation at its final compatibility check, without
/// being taken for absent. The Restore never writes the live database, and
/// every reservation settles. With the values restored, Restore proceeds.
#[test]
fn live_metadata_is_relied_on_only_in_its_representation() {
    use rusqlite::types::Value as Stored;
    let fx = Fixture::new();
    let backup = fx.backup();
    let token = meta(&fx.database, WORKSPACE_TOKEN_KEY).unwrap();
    let generation = meta(&fx.database, GENERATION_KEY).unwrap();
    // The producers' representations: the initializer's generation and the
    // binding's token.
    assert!(is_generation(&generation) && generation.len() == GENERATION_BYTES, "{generation}");
    assert!(crate::persistence::is_workspace_token(&token) && token.len() == TOKEN_BYTES, "{token}");
    // The live schema's triggers (migration 049) admit only a 128-bit
    // lowercase hex generation. A database written past them is stood for by
    // setting them aside around each change and putting them back as they
    // were.
    let triggers: Vec<String> = {
        let conn = connection(&fx.database);
        let mut statement = conn.prepare("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'app_meta_creation_generation%'").unwrap();
        let triggers = statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        drop(statement);
        conn.close().unwrap();
        triggers
    };
    assert_eq!(triggers.len(), 3, "{triggers:?}");
    let set = |key: &str, value: Stored| {
        let conn = connection(&fx.database);
        conn.execute_batch(
            "BEGIN IMMEDIATE; DROP TRIGGER app_meta_creation_generation_insert; DROP TRIGGER app_meta_creation_generation_update;
             DROP TRIGGER app_meta_creation_generation_delete;",
        )
        .unwrap();
        conn.execute("UPDATE app_meta SET value = ?2 WHERE key = ?1", params![key, value]).unwrap();
        for trigger in &triggers {
            conn.execute_batch(trigger).unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        conn.close().unwrap();
    };
    let huge = 8usize << 20;
    let token_refusal = |why: &'static str| (Some("refused"), Some("workspace_ownership"), why);
    let generation_failure = |why: &'static str| (Some("failed"), None, why);
    let cases = [
        (WORKSPACE_TOKEN_KEY, Stored::Text("0".repeat(huge)), token_refusal("longer than a workspace token")),
        (WORKSPACE_TOKEN_KEY, Stored::Blob(token.clone().into_bytes()), token_refusal("not stored as text")),
        (WORKSPACE_TOKEN_KEY, Stored::Text(token.to_uppercase()), token_refusal("workspace token is malformed")),
        (WORKSPACE_TOKEN_KEY, Stored::Text(token[..63].to_owned()), token_refusal("workspace token is malformed")),
        (GENERATION_KEY, Stored::Text("0".repeat(huge)), generation_failure("creation generation is longer than its representation")),
        (GENERATION_KEY, Stored::Blob(generation.clone().into_bytes()), generation_failure("creation generation is not stored as text")),
        (GENERATION_KEY, Stored::Text(generation.to_uppercase()), generation_failure("creation generation is malformed")),
    ];
    for (key, value, (outcome, refusal, why)) in cases {
        set(key, value);
        let before = live_files(&fx.database);
        let ended = prepare(&fx, &backup);
        eprintln!("F03 preparation, {key}: {ended}");
        assert_eq!((ended["outcome"].as_str(), ended["refusal"].as_str()), (outcome, refusal), "{key}: {ended}");
        assert!(ended["failure"].as_str().unwrap().contains(why), "{key}: {ended}");
        assert_eq!(live_files(&fx.database), before, "{key}: the Restore never writes the live database");
        assert!(fx.restore_directories().is_empty(), "{key}");
        for resource in [Resource::Structures, Resource::StagedValidations] {
            assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{key}: {resource:?}");
        }
        set(key, Stored::Text(if key == GENERATION_KEY { generation.clone() } else { token.clone() }));
    }

    // At the installation's final compatibility check.
    for (value, why) in [
        (Stored::Text("0".repeat(huge)), "longer than a workspace token"),
        (Stored::Blob(token.clone().into_bytes()), "not stored as text"),
        (Stored::Text(token.replace(|c: char| c.is_ascii_digit(), "g")), "workspace token is malformed"),
    ] {
        let prepared = prepare(&fx, &backup);
        assert_eq!(prepared["outcome"], "prepared", "{prepared}");
        set(WORKSPACE_TOKEN_KEY, value);
        let before = live_files(&fx.database);
        let refused = install(&fx, prepared["token"].as_str().unwrap());
        eprintln!("F03 installation: {refused}");
        assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("workspace_ownership")), "{refused}");
        assert!(refused["failure"].as_str().unwrap().contains(why), "{refused}");
        assert_eq!(live_files(&fx.database), before);
        assert_eq!(fx.composition.generation(), fx.generation);
        assert!(!fx.authority.excluding() && matches!(fx.authority.slot().held, Held::Empty) && fx.engine.exclusion() == Exclusion::None);
        assert!(fx.restore_directories().is_empty(), "the refused installation's preparation is discarded");
        for resource in [Resource::Structures, Resource::StagedValidations] {
            assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
        set(WORKSPACE_TOKEN_KEY, Stored::Text(token.clone()));
        assert_eq!(fx.served_generation().unwrap(), fx.generation);
    }

    let [_, installed, settled] = restore(&fx, &backup);
    assert_eq!((installed["outcome"].as_str(), settled["outcome"].as_str()), (Some("installed"), Some("settled")));
    assert_ne!(meta(&fx.database, GENERATION_KEY).as_deref(), Some(generation.as_str()), "the generation is rotated");
    assert_eq!(meta(&fx.database, WORKSPACE_TOKEN_KEY), Some(token));
    fx.backup();
    fx.finish();
}

/// C2-R1-F03: every live value is classified by its representation without
/// a value longer than it being loaded: absence, NULL, another storage class,
/// a longer value and a malformed one are each told apart.
#[test]
fn live_metadata_values_are_classified_by_their_representation() {
    use rusqlite::types::Value as Stored;
    let scratch = Scratch::new();
    let (stage, live) = (scratch.path.join("stage.db"), scratch.path.join("live.db"));
    for path in [&stage, &live] {
        Connection::open(path).unwrap().execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value)").unwrap();
    }
    let generation = random_hex(16).unwrap();
    assert!(is_generation(&generation) && generation.len() == GENERATION_BYTES, "a Restore's fresh generation");
    let token = "0123456789abcdef".repeat(4);
    let representations: [(&str, usize, fn(&str) -> bool, &str); 2] =
        [(GENERATION_KEY, GENERATION_BYTES, is_generation, &generation), (WORKSPACE_TOKEN_KEY, TOKEN_BYTES, crate::persistence::is_workspace_token, &token)];
    for (key, bytes, canonical, valid) in representations {
        let cases = [
            (None, Ok(None)),
            (Some(Stored::Text(valid.to_owned())), Ok(Some(valid.to_owned()))),
            (Some(Stored::Null), Err(Unusable::Null)),
            (Some(Stored::Integer(1)), Err(Unusable::NotText)),
            (Some(Stored::Real(0.5)), Err(Unusable::NotText)),
            (Some(Stored::Blob(valid.as_bytes().to_vec())), Err(Unusable::NotText)),
            (Some(Stored::Text(format!("{valid}0"))), Err(Unusable::Oversized)),
            (Some(Stored::Text("0".repeat(1 << 20))), Err(Unusable::Oversized)),
            (Some(Stored::Text(valid[..bytes - 1].to_owned())), Err(Unusable::Malformed)),
            (Some(Stored::Text(valid.to_uppercase())), Err(Unusable::Malformed)),
            (Some(Stored::Text(String::new())), Err(Unusable::Malformed)),
        ];
        for (value, expected) in cases {
            let writer = Connection::open(&live).unwrap();
            writer.execute("DELETE FROM app_meta", []).unwrap();
            if let Some(value) = &value {
                writer.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", params![key, value]).unwrap();
            }
            writer.close().unwrap();
            let conn = open_attached(&stage, &live, false).unwrap();
            let (read, peak) = measure_charged(|| live_meta(&conn, key, bytes, canonical).unwrap());
            assert_eq!(read, expected, "{key}: {value:?}");
            assert!(peak < 16 << 10, "{key}: Rust peak {peak}");
            conn.close().unwrap();
        }
    }
}

/// SQLite's and Rust's memory while the identity and live metadata are read
/// from values far longer than their representations, against the unbounded
/// reading of the same value (run explicitly and alone: SQLite's high-water
/// mark is the process's).
#[test]
#[ignore = "SQLite memory qualification; run explicitly and alone"]
fn metadata_reads_stay_within_their_representations() {
    use rusqlite::types::Value as Stored;
    let sqlite = |reset: bool| unsafe { (rusqlite::ffi::sqlite3_memory_used(), rusqlite::ffi::sqlite3_memory_highwater(i32::from(reset))) };
    let scratch = Scratch::new();
    let (stage, live) = (scratch.path.join("stage.db"), scratch.path.join("live.db"));
    for path in [&stage, &live] {
        Connection::open(path).unwrap().execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
    }
    let mut bounded = Vec::new();
    for length in [1usize << 20, 8 << 20, 32 << 20] {
        for (kind, value) in [("text", Stored::Text("0".repeat(length))), ("blob", Stored::Blob(vec![b'0'; length]))] {
            for path in [&stage, &live] {
                let writer = Connection::open(path).unwrap();
                for key in [IDENTITY_KEY, GENERATION_KEY, WORKSPACE_TOKEN_KEY] {
                    writer.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", params![key, value]).unwrap();
                }
                writer.close().unwrap();
            }
            let conn = open_attached(&stage, &live, false).unwrap();
            conn.execute_batch("PRAGMA cache_size = -256; PRAGMA live.cache_size = -256").unwrap();
            let measured = |what: &str, read: &dyn Fn() -> String| {
                let (used, _) = sqlite(true);
                let (result, peak) = measure_charged(read);
                let (_, highwater) = sqlite(false);
                let beyond = highwater - used;
                println!("SQLITE {what} {kind} of {length} bytes: high water {beyond} beyond {used}; Rust peak {peak}; {result}");
                (beyond, peak)
            };
            let readings = [
                measured("identity", &|| format!("{:?}", crate::persistence::identity::read(&conn).unwrap())),
                measured("staged identity carried", &|| format!("{:?}", carries_identity(&conn, Some(CURRENT)).unwrap())),
                measured("live generation", &|| format!("{:?}", live_meta(&conn, GENERATION_KEY, GENERATION_BYTES, is_generation).unwrap())),
                measured("live token", &|| format!("{:?}", live_token(&conn).unwrap())),
                measured("staged generation", &|| {
                    format!("{:?}", transform::bounded_meta(&conn, transform::Schema::Main, GENERATION_KEY, GENERATION_BYTES).unwrap())
                }),
            ];
            let (unbounded, _) = measured("unbounded identity (reference)", &|| {
                let loaded = conn
                    .query_row("SELECT value FROM main.app_meta WHERE key = ?1", [IDENTITY_KEY], |row| Ok(row.get_ref(0)?.as_bytes().map_or(0, <[u8]>::len)))
                    .unwrap();
                format!("loaded {loaded}")
            });
            assert!(usize::try_from(unbounded).unwrap() >= length, "the reference loads the value: {unbounded}");
            for (beyond, peak) in readings {
                assert!(beyond < 128 << 10, "SQLite high water {beyond} for {length}");
                assert!(peak < 16 << 10, "Rust peak {peak} for {length}");
                bounded.push(beyond);
            }
            conn.close().unwrap();
        }
    }
    let (least, most) = (bounded.iter().min().unwrap(), bounded.iter().max().unwrap());
    println!("SQLITE bounded readings: high water {least} to {most} over 1, 8 and 32 MiB values");
    assert!(most - least < 16 << 10, "the bounded readings do not grow with the value: {least}..{most}");
}

/// SQLite's own memory while the notification part reads a large stored
/// document, and while oversized record values are classified and compared
/// (run explicitly and alone: SQLite's high-water mark is the process's).
#[test]
#[ignore = "SQLite memory qualification; run explicitly and alone"]
fn sqlite_memory_follows_the_coverage() {
    let sqlite = |reset: bool| unsafe { (rusqlite::ffi::sqlite3_memory_used(), rusqlite::ffi::sqlite3_memory_highwater(i32::from(reset))) };
    for length in [1usize << 20, 8 << 20, 32 << 20] {
        let document = seed_with(&format!(r#","legacy":"{}""#, "x".repeat(length)));
        let (_scratch, database) = notification_database(Some(&document));
        let conn = connection(&database);
        conn.execute_batch("PRAGMA cache_size = -256; BEGIN").unwrap();
        let stored = notifications::stored_bytes(&conn).unwrap();
        let (used, _) = sqlite(true);
        notifications::disable(&conn, "2026-12-20T00:00:00.000Z", "UTC", stored).unwrap();
        let (_, highwater) = sqlite(false);
        conn.execute_batch("COMMIT").unwrap();
        let beyond = highwater - used;
        println!("SQLITE settings stored {stored} bytes: high water {beyond} beyond {used}");
        assert!(u64::try_from(beyond).unwrap() <= stored + (1 << 20), "{beyond} > {stored} + 1 MiB");
        conn.close().unwrap();
    }
    for length in [1usize << 20, 8 << 20, 32 << 20] {
        let (_scratch, database) = notification_database(None);
        let conn = connection(&database);
        conn.execute_batch("PRAGMA ignore_check_constraints = ON").unwrap();
        conn.execute("UPDATE release_notification_occurrences SET schedule_fingerprint = ?1", [format!("{}", "f".repeat(length))]).unwrap();
        conn.execute("UPDATE releases SET planned_date = ?1", [format!("2027-01-01{}", "0".repeat(length))]).unwrap();
        conn.execute_batch("PRAGMA ignore_check_constraints = OFF; PRAGMA cache_size = -256; BEGIN").unwrap();
        let stored = notifications::stored_bytes(&conn).unwrap();
        let (used, _) = sqlite(true);
        notifications::disable(&conn, "2026-12-20T00:00:00.000Z", "UTC", stored).unwrap();
        let (_, highwater) = sqlite(false);
        conn.execute_batch("COMMIT").unwrap();
        println!("SQLITE records of {length} bytes classified: high water {} beyond {used}", highwater - used);
        conn.close().unwrap();
    }
    // Records of the most the schema admits in every column, identical (all
    // compared) and differing in each item's last column (all loaded).
    for differing in [false, true] {
        let conn = records_pair();
        for schema in ["main", "live"] {
            record(&conn, schema, &"a".repeat(32), "executing", &["slot-1", "slot-2"]);
            maximal(&conn, schema, "x");
        }
        if differing {
            conn.execute("UPDATE main.native_operation_items SET legacy = 'y' || substr(legacy, 2)", []).unwrap();
        }
        let (used, _) = sqlite(true);
        let compared = workspace::compare(&conn, None).unwrap();
        let (_, highwater) = sqlite(false);
        assert_eq!(compared.is_ok(), !differing, "{compared:?}");
        let beyond = u64::try_from(highwater - used).unwrap();
        println!("SQLITE widest records compared (differing {differing}): high water {beyond} beyond {used}, covered {}", workspace::COMPARED_BYTES);
        assert!(beyond <= workspace::COMPARED_BYTES, "{beyond}");
    }
    // A record longer than the schema admits is refused from its stored
    // lengths: SQLite loads none of it.
    for length in [1usize << 20, 8 << 20, 32 << 20] {
        let value = "r".repeat(length);
        let conn = records_pair();
        for schema in ["main", "live"] {
            record(&conn, schema, "a", "executing", &["slot-1"]);
            conn.execute(&format!("UPDATE {schema}.native_operations SET registration_context = ?1"), [&value]).unwrap();
        }
        drop(value);
        let (used, _) = sqlite(true);
        assert!(workspace::compare(&conn, None).is_err());
        let (_, highwater) = sqlite(false);
        let beyond = u64::try_from(highwater - used).unwrap();
        println!("SQLITE records of {length} bytes refused: high water {beyond} beyond {used}");
        assert!(beyond <= workspace::COMPARED_BYTES, "{beyond}");
    }
}

/// R1-F07: a wall-clock minute resolves on its own date as ECMAScript's
/// `Date` resolves it; in the test process's zone (UTC in the qualification
/// container) every real date does, and an impossible or two-digit-year
/// date does not.
#[test]
fn local_dates_resolve_as_ecmascript_dates_do() {
    let utc = std::env::var("TZ").map_or(true, |tz| tz.is_empty() || tz == "UTC" || tz == "Etc/UTC");
    if !utc {
        eprintln!("skipped: the process zone is not UTC");
        return;
    }
    assert!(notifications::fingerprint(Some("2027-03-14"), Some("02:30"), "09:00", "UTC").is_some());
    assert!(notifications::fingerprint(Some("2028-02-29"), None, "23:59", "UTC").is_some());
    assert!(notifications::fingerprint(Some("2027-02-29"), None, "09:00", "UTC").is_none());
    assert!(notifications::fingerprint(Some("2027-04-31"), None, "09:00", "UTC").is_none());
    assert!(notifications::fingerprint(Some("2027-01-00"), None, "09:00", "UTC").is_none());
    assert!(notifications::fingerprint(Some("0099-01-01"), None, "09:00", "UTC").is_none());
}

/// The zone a differential run classifies under: the name its client gives
/// (`CREATORCRATE_ZONE_NAME`), or, without one, the native fallback.
fn differential_zone() -> String {
    std::env::var("CREATORCRATE_ZONE_NAME").ok().filter(|zone| !zone.is_empty()).unwrap_or_else(notifications::zone_name)
}

/// R1-F07 differential qualification (run explicitly, under a chosen
/// environment): for each fixture line of `CREATORCRATE_ZONE_FIXTURES`
/// (`date|time|default time`), the fingerprint under the differential zone
/// as JSON, for comparison with the application's own
/// `resolveReleaseSchedule` in the same environment.
#[test]
#[ignore = "differential qualification; run explicitly"]
fn zone_differential() {
    let zone = differential_zone();
    println!("ZONE_NAME {zone}");
    let fixtures = std::env::var("CREATORCRATE_ZONE_FIXTURES").unwrap();
    for line in fixtures.lines().filter(|line| !line.is_empty()) {
        let [date, time, default]: [&str; 3] = line.split('|').collect::<Vec<_>>().try_into().unwrap();
        let fingerprint = notifications::fingerprint(Some(date), (!time.is_empty()).then_some(time), default, &zone);
        println!("ZONE {}", json!({ "fixture": line, "fingerprint": fingerprint }));
    }
}

/// R1-F07 differential qualification of the transformation itself (run
/// explicitly): disables the release notifications of the database at
/// `CREATORCRATE_ZONE_DATABASE` under `CREATORCRATE_ZONE_NAME`, as a Restore
/// preparation does.
#[test]
#[ignore = "differential qualification; run explicitly"]
fn zone_differential_disable() {
    let zone = differential_zone();
    let database = PathBuf::from(std::env::var("CREATORCRATE_ZONE_DATABASE").unwrap());
    let conn = Connection::open(&database).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let stored = notifications::stored_bytes(&conn).unwrap();
    let disabled = notifications::disable(&conn, "2026-12-20T00:00:00.000Z", &zone, stored).unwrap();
    conn.execute_batch("COMMIT").unwrap();
    println!("DISABLED {}", json!({ "disabled": disabled.disabled, "cancelled": disabled.cancelled }));
}

// ---- C3-R1-F01: native preparation ownership under the production limits ----

/// Holds every staged validation unit of the session, as a reservation of
/// its own, so preparations and Backups wait at their eligibility.
fn hold_units(fx: &Fixture) -> crate::jobs::Reservation {
    let units = fx.engine.resources().capacities().get(Resource::StagedValidations).total;
    fx.engine.resources().reserve(Class::Ordinary, &[(Resource::StagedValidations, units)]).unwrap()
}

fn units_in_use(fx: &Fixture) -> usize {
    fx.engine.resources().in_use(Resource::StagedValidations).count
}

fn is_terminal(fx: &Fixture, id: u64) -> bool {
    !matches!(fx.engine.status(id).unwrap().state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running)
}

/// Preparation jobs delivered one right after another (the engine selects
/// the grant's next gated job once the previous one is authorized). With the
/// staged validation units held, none can finish, so every one of them
/// begins while the others are in progress.
fn prepare_together(fx: &Fixture, filename: &str, count: usize) -> Vec<u64> {
    (0..count).map(|_| submit(fx, json!({ "operation": "restore_prepare", "filename": filename }))).collect()
}

/// Of jobs delivered together, the refused ones (ended while the owner still
/// waits) and the one that owns the authority.
fn refused_and_owner(fx: &Fixture, ids: &[u64]) -> (Vec<Value>, u64) {
    eventually("every competing preparation ends", || ids.iter().filter(|&&id| is_terminal(fx, id)).count() == ids.len() - 1);
    let owner = ids.iter().copied().find(|&id| !is_terminal(fx, id)).unwrap();
    let refused: Vec<Value> = ids.iter().filter(|&&id| id != owner).map(|&id| outcome(&terminal(&fx.engine, id))).collect();
    for competing in &refused {
        assert_eq!((competing["outcome"].as_str(), competing["refusal"].as_str()), (Some("refused"), Some("busy")), "{competing}");
        assert!(competing["failure"].as_str().unwrap().contains("in progress"), "{competing}");
        assert!(competing["token"].is_null() && competing["reference"].is_null(), "{competing}");
    }
    (refused, owner)
}

/// C3-R1-F01 (verification 1, 2, 6, 9, 10): under the production limits a
/// preparation owns the authority from its job's start. While it waits for
/// its staged validation, a competing preparation is refused `busy` at once,
/// reserving nothing and creating no stage. An observation reports
/// `preparing` and no reference, and no discard, installation or settlement
/// names it, so nothing removes it. It then becomes the held preparation,
/// with the same stage, and installs.
#[test]
fn a_preparation_in_progress_owns_the_authority_alone() {
    let fx = Fixture::production();
    assert_eq!(fx.engine.resources().capacities().get(Resource::StagedValidations).total.count, 3);
    let backup = fx.backup();
    let holding = preparation_holding(&fx);
    let units = hold_units(&fx);
    let owner = submit(&fx, json!({ "operation": "restore_prepare", "filename": backup }));
    eventually("the preparation waits for its staged validation", || fx.engine.eligible(owner).is_some() && fx.restore_directories().len() == 1);
    let stage = fx.restore_directories();
    assert_eq!(structures(&fx), holding);
    let observed = observe(&fx);
    assert_eq!((observed["held"].as_str(), observed["reference"].as_str()), (Some("preparing"), None), "{observed}");

    let started = Instant::now();
    let competing = prepare(&fx, &backup);
    eprintln!("C4 competing preparation: {competing} after {:?}", started.elapsed());
    assert_eq!((competing["outcome"].as_str(), competing["refusal"].as_str()), (Some("refused"), Some("busy")), "{competing}");
    assert!(competing["failure"].as_str().unwrap().contains("in progress"), "{competing}");
    assert_eq!(structures(&fx), holding, "the competing preparation reserved nothing");
    assert_eq!(units_in_use(&fx), 3);
    assert_eq!(fx.restore_directories(), stage, "and created no stage");

    // Nothing names the preparation in progress: no token or reference exists.
    let stranger = "0123456789abcdef0123456789abcdef";
    assert_eq!(discard(&fx, stranger)["refusal"], "not_held");
    assert_eq!(discard_observed(&fx, &hex(&reference_of(stranger.as_bytes())))["refusal"], "not_held");
    assert_eq!(install(&fx, stranger)["refusal"], "not_prepared");
    assert_eq!(settle(&fx, stranger)["refusal"], "not_held");
    assert_eq!(fx.restore_directories(), stage, "nothing discarded it");
    assert_eq!(observe(&fx)["held"], "preparing");
    assert!(fx.engine.eligible(owner).is_some(), "it still waits");

    drop(units);
    let prepared = outcome(&terminal(&fx.engine, owner));
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let token = prepared["token"].as_str().unwrap().to_owned();
    assert_eq!(fx.restore_directories(), stage, "its own stage is held");
    assert_eq!(observed_reference(&fx), hex(&reference_of(token.as_bytes())));
    assert_eq!(structures(&fx), Restoring::retained_bytes(&fx.database));
    assert_eq!(install(&fx, &token)["outcome"], "installed");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert!(fx.restore_directories().is_empty());
    fx.finish();
}

/// C3-R1-F01 cycle A (verification 1 to 3, 8 to 10): two preparations
/// delivered together under the production limits, with `Structures` left
/// for both structures and one settings coverage, less a byte. Formerly each
/// kept its structure and waited for a coverage that could never fit while
/// the other kept its own. Now one owns the authority and the other is
/// refused before it reserves anything: the owner's coverage fits, and it
/// prepares, installs and settles while the contention is still held.
#[test]
fn concurrent_preparations_never_wait_on_each_other() {
    let fx = Fixture::production();
    let holding = preparation_holding(&fx);
    let stored = 256 << 10;
    let coverage = notifications::demand(stored);
    let backup = with_settings(&fx, "creatorcrate-2026-05-01T000000Z.sqlite", stored);
    let ordinary = ordinary_structures(&fx);
    let left = 2 * holding + coverage - 1;
    assert!(holding + coverage <= left && 2 * holding + coverage > left, "the formerly deadlocked interval");
    let contention = fx.engine.resources().reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, ordinary - left))]).unwrap();
    eprintln!("C4 cycle A: ordinary {ordinary}; structure {holding} each; coverage {coverage}; left {left}");

    // Every preparation begins before any could finish.
    let units = hold_units(&fx);
    let ids = prepare_together(&fx, &backup, 2);
    let (_, owner) = refused_and_owner(&fx, &ids);
    eventually("the owner waits for its staged validation", || fx.engine.eligible(owner).is_some());
    assert_eq!(structures(&fx), ordinary - left + holding, "only the owner holds its structure");
    assert_eq!(fx.restore_directories().len(), 1);
    drop(units);

    let prepared = outcome(&terminal(&fx.engine, owner));
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let token = prepared["token"].as_str().unwrap().to_owned();
    assert_eq!(install(&fx, &token)["outcome"], "installed");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(structures(&fx), ordinary - left, "everything but the contention is released");
    drop(contention);
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert!(fx.restore_directories().is_empty());
    let later = fx.backup();
    assert_eq!(discard(&fx, prepare(&fx, &later)["token"].as_str().unwrap())["outcome"], "discarded", "later preparations proceed");
    fx.finish();
}

/// C3-R1-F01 cycle B (verification 4, 5, 8 to 10): three preparations
/// delivered together under the production limits leave one owner; the
/// others reserve nothing, so they can neither keep validation units nor
/// `Structures`. Three Backup creations then hold their structures while
/// waiting for validation, and `Structures` is left so that the owner's
/// settings coverage fits only once they have released theirs. On the
/// production's own three units the owner waits for its coverage beside the
/// Backups' structures (observed), keeping at most one unit; the Backups
/// validate, publish and release, and the owner then prepares and installs.
#[test]
fn preparations_and_backups_progress_together_under_the_production_limits() {
    let fx = Fixture::production();
    let holding = preparation_holding(&fx);
    let stored = 256 << 10;
    let coverage = notifications::demand(stored);
    let backup = with_settings(&fx, "creatorcrate-2026-05-02T000000Z.sqlite", stored);
    // Only the live database grows, after the selected Backup was taken: each
    // Backup creation's staged integrity check then outlasts the owner's
    // validation and migration of its small stage, so the owner asks for its
    // coverage while the Backups still hold their structures.
    connection(&fx.database)
        .execute_batch(
            "CREATE TABLE c4_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             CREATE INDEX c4_rows_label ON c4_rows (label);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300000)
                 INSERT INTO c4_rows (id, label) SELECT i, hex(randomblob(16)) FROM n;",
        )
        .unwrap();
    let structure = Backing::structure_bytes(fx.composition.backups().unwrap().directory());
    let ordinary = ordinary_structures(&fx);
    // Beside the owner's structure: its coverage and one Backup's structure,
    // less a byte. The coverage fits only while no Backup holds its own.
    let beside = coverage + structure - 1;
    assert!(beside >= 3 * structure, "every Backup's structure fits beside the owner's");
    let contention = fx.engine.resources().reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, ordinary - holding - beside))]).unwrap();
    eprintln!("C4 cycle B: ordinary {ordinary}; preparation {holding}; coverage {coverage}; Backup structure {structure}; beside {beside}");

    let units = hold_units(&fx);
    let ids = prepare_together(&fx, &backup, 3);
    let (refused, owner) = refused_and_owner(&fx, &ids);
    assert_eq!(refused.len(), 2);
    eventually("the owner waits for its staged validation", || fx.engine.eligible(owner).is_some());
    assert_eq!(structures(&fx), ordinary - holding - beside + holding, "only the owner holds its structure");
    assert_eq!(fx.restore_directories().len(), 1);

    let creations: Vec<u64> = (0..3).map(|_| submit(&fx, json!({ "operation": "create" }))).collect();
    eventually("every Backup holds its structure and waits for validation", || {
        creations.iter().all(|&id| fx.engine.eligible(id).is_some()) && structures(&fx) == ordinary - beside + 3 * structure
    });
    assert!(structures(&fx) + coverage > ordinary, "the coverage cannot fit while a Backup holds its structure");

    // The production's own three units: none is held but the jobs' own.
    drop(units);
    let (mut waited, mut peak) = (false, 0);
    let deadline = Instant::now() + WAIT;
    while !is_terminal(&fx, owner) {
        let units = units_in_use(&fx);
        if fx.engine.eligible(owner).is_some() && units > 0 && structures(&fx) > ordinary - beside {
            // Waiting for its coverage while Backups hold theirs: what the
            // Backups validate on meanwhile.
            waited = true;
            peak = peak.max(units);
        }
        assert!(Instant::now() < deadline, "the owner never progressed");
        std::thread::sleep(Duration::from_millis(1));
    }
    for id in &creations {
        let created = outcome(&terminal(&fx.engine, *id));
        assert_eq!(created["outcome"], "published", "{created}");
    }
    let prepared = outcome(&terminal(&fx.engine, owner));
    eprintln!("C4 cycle B: owner {prepared}; observed waiting beside a Backup's structure: {waited}; most units the Backups held meanwhile: {peak}");
    assert!(waited, "the owner waited for its coverage while the Backups held their structures");
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    let token = prepared["token"].as_str().unwrap().to_owned();
    assert_eq!(install(&fx, &token)["outcome"], "installed");
    assert_eq!(settle(&fx, &token)["outcome"], "settled");
    assert_eq!(structures(&fx), ordinary - holding - beside);
    drop(contention);
    for resource in [Resource::Structures, Resource::StagedValidations] {
        assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
    assert!(fx.restore_directories().is_empty());
    fx.finish();
}

/// C3-R1-F01 (verification 7, 8, 10): every way a preparation ends releases
/// its ownership, after its stage and reservations are released, so the next
/// preparation proceeds: refusals before and after staging, an invalid
/// Backup, a malformed identity, and a stop while it waits.
#[test]
fn every_end_of_a_preparation_releases_its_ownership() {
    let fx = Fixture::production();
    let backup = fx.backup();
    let released = |what: &str| {
        assert_eq!(observe(&fx)["held"], "none", "{what}");
        assert!(fx.restore_directories().is_empty(), "{what}");
        for resource in [Resource::Structures, Resource::StagedValidations] {
            assert_eq!(fx.engine.resources().in_use(resource), Need::default(), "{what}: {resource:?}");
        }
    };
    assert_eq!(prepare(&fx, "app.db")["refusal"], "not_managed");
    released("not managed");
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-06T000000Z.sqlite")["refusal"], "not_found");
    released("not found");
    fs::write(fx.backups().join("creatorcrate-2026-01-02T000000Z.sqlite"), b"not a database at all, but long enough").unwrap();
    assert_eq!(prepare(&fx, "creatorcrate-2026-01-02T000000Z.sqlite")["outcome"], "invalid");
    released("invalid");
    let malformed = fx.derived("creatorcrate-2026-01-03T000000Z.sqlite", |conn| {
        conn.execute("UPDATE app_meta SET value = 'not-an-identity' WHERE key = ?1", [IDENTITY_KEY]).unwrap();
    });
    assert_eq!(prepare(&fx, &malformed)["refusal"], "malformed_identity");
    released("malformed identity");

    // Stopped while it waits for its staged validation.
    let units = hold_units(&fx);
    let stopping = submit(&fx, json!({ "operation": "restore_prepare", "filename": backup }));
    eventually("the preparation waits", || fx.engine.eligible(stopping).is_some() && fx.restore_directories().len() == 1);
    fx.engine.cancel(stopping).unwrap();
    assert_eq!(outcome(&terminal(&fx.engine, stopping))["outcome"], "stopped");
    assert_eq!(units_in_use(&fx), 3);
    drop(units);
    released("stopped");

    let token = prepare(&fx, &backup)["token"].as_str().unwrap().to_owned();
    assert_eq!(discard(&fx, &token)["outcome"], "discarded");
    released("discarded");
    fx.finish();
}

/// C3-R1-F01 (verification 7): the session's retirement ends a preparation
/// that waits, which removes its stage, releases its reservations and ends
/// its ownership.
#[test]
fn a_retired_preparation_releases_its_ownership() {
    let fx = Fixture::production();
    let backup = fx.backup();
    let units = hold_units(&fx);
    let waiting = submit(&fx, json!({ "operation": "restore_prepare", "filename": backup }));
    eventually("the preparation waits", || fx.engine.eligible(waiting).is_some() && fx.restore_directories().len() == 1);
    fx.engine.retire();
    assert_eq!(outcome(&terminal(&fx.engine, waiting))["outcome"], "stopped");
    assert!(matches!(fx.authority.slot().held, Held::Empty));
    assert!(fx.restore_directories().is_empty());
    assert_eq!(structures(&fx), 0);
    drop(units);
    fx.finish();
}

/// C3-R1-F01 (verification 7): claims are decided under the authority's
/// lock and released only by their own holder. A stale claim never releases
/// a later one, and a preparation dropped without ending (its job never
/// resumed) removes its stage and ends its own ownership.
#[test]
fn a_stale_preparation_never_releases_a_later_claim() {
    let fx = Fixture::new();
    let first = fx.authority.claim_preparation().unwrap();
    assert_eq!(fx.authority.claim_preparation(), Err(("busy", "another Restore's preparation is in progress")));
    fx.authority.release_preparation(first);
    assert!(matches!(fx.authority.slot().held, Held::Empty));
    let second = fx.authority.claim_preparation().unwrap();
    assert_ne!(first, second);
    fx.authority.release_preparation(first);
    fx.authority.release_preparation(0);
    assert!(fx.authority.owns_preparation(second) && !fx.authority.owns_preparation(first) && !fx.authority.owns_preparation(0));

    // Dropped between its steps, it removes its stage and ends its claim.
    let directory = fx.authority.create_directory().unwrap();
    fs::write(directory.join(STAGE), b"stage").unwrap();
    let dropped = Restoring {
        composition: Arc::clone(&fx.composition),
        authority: Arc::clone(&fx.authority),
        request: None,
        zone: None,
        state: State::Preparing(Box::new(Preparing::Copied { directory: directory.clone(), filename: "x".to_owned() })),
        outcome: RestoreOutcome::new("restore_prepare"),
        held: None,
        retained: None,
        unit: None,
        transient: None,
        claim: second,
    };
    drop(dropped);
    assert!(!directory.exists());
    assert!(matches!(fx.authority.slot().held, Held::Empty));

    // A preparation's job dropped before it reserved anything; a competing
    // one refused meanwhile never ends the owner's claim.
    let request = || Request::Prepare { filename: "creatorcrate-2026-01-01T000000Z.sqlite".to_owned(), time_zone: None };
    let Next::Await(owner, Wait::Reserve { .. }) = Restoring::begin(Arc::clone(&fx.composition), request()) else { panic!("not reserving") };
    let Next::Await(competing, Wait::Yield) = Restoring::begin(Arc::clone(&fx.composition), request()) else { panic!("not refused") };
    assert!(matches!(fx.authority.slot().held, Held::Preparing { .. }));
    drop(competing);
    assert!(matches!(fx.authority.slot().held, Held::Preparing { .. }), "the refused one ends nothing");
    drop(owner);
    assert!(matches!(fx.authority.slot().held, Held::Empty));
    fx.finish();
}

/// MS-WP4-D01-R8: what the preparation ownership adds to the Restore's
/// representation and claims, for the reference 54-byte database path.
#[test]
fn preparation_ownership_accounting() {
    let path = PathBuf::from(format!("/{}", "d".repeat(53)));
    assert_eq!(path.as_os_str().len(), 54);
    let base = Restoring::structure_bytes(&path);
    let installation = base + workspace::COMPARISON_BYTES;
    let retained = Restoring::retained_bytes(&path);
    let preparation = installation + retained;
    eprintln!(
        "C4 accounting: Restoring {} Slot {} Held {} State {} Preparing {}; base {base} installation {installation} retained {retained} preparation {preparation}",
        size_of::<Restoring>(),
        size_of::<Slot>(),
        size_of::<Held>(),
        size_of::<State>(),
        size_of::<Preparing>(),
    );
    assert_eq!(retained, 636, "the retained record is unchanged");
    assert_eq!(workspace::COMPARISON_BYTES, 330_908);
}
