//! Backup jobs end to end on the engine, over a real WAL application
//! database (DBF-L4-WP3: A08, A09 and the managed storage contract).

use std::os::unix::fs::symlink;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::{Duration, Instant};

use rusqlite::params;

use super::*;
use crate::archive::tests::waiting_token;
use crate::category::tests::{bind_project, connection, engine_with_writer, terminal};
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Snapshot, Work};
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");
const IDENTITY: &str = "00112233445566778899aabbccddeeff";
const WAIT: Duration = Duration::from_secs(30);

/// A WAL application database (every migration applied) with projects 7 and
/// 8 and a category of each, an enrolled logical identity, and enough
/// committed content that a snapshot takes several steps; the installation
/// root is the scratch directory, so Backups go to `<scratch>/backups`.
struct Fixture {
    scratch: Scratch,
    database: PathBuf,
    composition: Arc<Composition>,
}

impl Fixture {
    fn new(retention: u64) -> Fixture {
        Fixture::at("app.db", retention)
    }

    fn at(database: &str, retention: u64) -> Fixture {
        let scratch = Scratch::new();
        let projects = scratch.subdir("projects");
        let native = scratch.subdir("native");
        if let Some(parent) = Path::new(database).parent().filter(|p| !p.as_os_str().is_empty()) {
            scratch.subdir(parent.to_str().unwrap());
        }
        let path = application_database(&scratch, database, Some(EFFECTS_SQL));
        bind_project(&path);
        let conn = connection(&path);
        // The ledger the application's initialization records every shipped
        // migration in (src/db.js, persistence::initialize).
        conn.execute_batch("CREATE TABLE schema_migrations (filename TEXT PRIMARY KEY, applied_at TEXT NOT NULL);").unwrap();
        for migration in crate::persistence::initialize::inventory::REQUIRED {
            conn.execute("INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, datetime('now'))", [migration]).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (8, 'q', '8-q', 'tbd', 'images', '8-q');
             INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (40, 7, 'Final', 'final', 0, 1), (50, 8, 'Other', 'other', 0, 1);
             CREATE TABLE backup_test_filler (id INTEGER PRIMARY KEY, data BLOB NOT NULL);",
        )
        .unwrap();
        conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", params![crate::persistence::identity::IDENTITY_KEY, IDENTITY])
            .unwrap();
        for id in 0..400 {
            conn.execute("INSERT INTO backup_test_filler (id, data) VALUES (?1, zeroblob(8000))", [id]).unwrap();
        }
        drop(conn);
        let composition = Composition::open(&path, GENERATION, &projects, &native, "projects")
            .unwrap()
            .with_backups(Managed::new(&scratch.path, &path, retention));
        Fixture { scratch, database: path, composition: Arc::new(composition) }
    }

    fn managed(&self) -> &Managed {
        self.composition.backups().unwrap()
    }

    fn backups(&self) -> PathBuf {
        self.scratch.path.join(DIRECTORY)
    }

    /// The managed directory's entries, sorted.
    fn entries(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.backups()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// A historical Backup `name` holding `migrations` in its ledger, in
    /// DELETE journal mode, with modification time `seconds`.
    fn historical(&self, name: &str, migrations: &[&str], seconds: i64) -> PathBuf {
        fs::create_dir_all(self.backups()).unwrap();
        let path = self.backups().join(name);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (filename TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        for migration in migrations {
            conn.execute("INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, 'then')", [migration]).unwrap();
        }
        drop(conn);
        set_mtime(&path, seconds);
        path
    }
}

fn set_mtime(path: &Path, seconds: i64) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).unwrap())).unwrap();
}

/// Submits a Backup job with `specification` and authorizes it at its gate,
/// checking that it holds no grant and no footprint there.
fn submit(fx: &Fixture, engine: &Engine, submission: u64, specification: Value) -> u64 {
    let work = Work::Continuation(Box::new(Backing::new(Arc::clone(&fx.composition), GRANT.to_owned())));
    let id = engine.submit_gated(submission, GRANT, work).unwrap().id;
    let token = waiting_token(engine, id);
    assert_eq!(engine.authority(id), Some((false, Some(false))), "phased: no grant, no footprint");
    let bytes = specification.to_string().into_bytes();
    let declared = Declared { bytes: bytes.len(), paths: 0 };
    engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
    id
}

fn outcome(snapshot: &Snapshot) -> Value {
    summary(snapshot.result.as_ref().expect("a retained outcome")).expect("a Backup outcome")[KIND].clone()
}

fn create(fx: &Fixture, engine: &Engine, submission: u64) -> Value {
    let done = terminal(engine, submit(fx, engine, submission, json!({ "operation": "create" })));
    outcome(&done)
}

fn run(fx: &Fixture, engine: &Engine, submission: u64, specification: Value) -> Value {
    outcome(&terminal(engine, submit(fx, engine, submission, specification)))
}

/// The session's read service over the fixture's database, with its own
/// provisional ledger.
fn read_service(fx: &Fixture) -> (crate::reads::Reads, Arc<crate::jobs::Ledger>) {
    let ledger = Arc::new(crate::jobs::Ledger::new(crate::jobs::resources::Capacities::provisional(100, 60_000, 1700, 1, 0), || {}));
    (crate::reads::Reads::start(&fx.database, GENERATION, Arc::clone(&ledger)).unwrap(), ledger)
}

/// Submits the Backup read `kind` of `request` to `reads`, as the protocol
/// does, and returns its number.
fn submit_read(fx: &Fixture, reads: &crate::reads::Reads, kind: &str, request: Value) -> Result<u64, crate::reads::Refused> {
    let read = read(Arc::clone(fx.composition.backups().unwrap()), kind, request.as_object().unwrap()).unwrap();
    reads.submit_backup(READ_FAILED, read)
}

/// The answer of read `id` once it is no longer pending.
fn answered(reads: &crate::reads::Reads, id: u64) -> crate::reads::View {
    let deadline = Instant::now() + WAIT;
    loop {
        let view = reads.query(id).unwrap();
        if view != crate::reads::View::Pending {
            return view;
        }
        assert!(Instant::now() < deadline, "read {id} never completed");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Validates the Backup read `kind` of `request` and serves it on the
/// session's read service, as the protocol does.
fn served(fx: &Fixture, kind: &str, request: Value) -> Result<Value, (&'static str, String)> {
    let read = read(Arc::clone(fx.composition.backups().unwrap()), kind, request.as_object().unwrap())?;
    let (reads, ledger) = read_service(fx);
    let id = reads.submit_backup(READ_FAILED, read).unwrap();
    let answer = match answered(&reads, id) {
        crate::reads::View::Completed(value) => Ok(value),
        crate::reads::View::Failed(code, message) => Err((code, message)),
        crate::reads::View::Pending => unreachable!(),
    };
    reads.release(id).unwrap();
    reads.retire();
    assert!(reads.join_by(Instant::now() + WAIT) && reads.closed_cleanly());
    assert_eq!(ledger.in_use(Resource::Reads), Need::default());
    answer
}

fn idle(engine: &Engine) {
    assert!(engine.join().settled());
    for resource in [Resource::Structures, Resource::Specifications] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
}

/// Open descriptors of this process naming a path beneath `under`.
fn open_beneath(under: &Path) -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
        .filter(|target| target.starts_with(under))
        .count()
}

/// A validity answer of a listed Backup without its listing metadata
/// (`entry`, which follows the file's modification time and size), checked
/// present.
fn validity_only(view: crate::reads::View) -> crate::reads::View {
    match view {
        crate::reads::View::Completed(mut value) => {
            let entry = value.as_object_mut().unwrap().remove("entry");
            assert!(entry.as_ref().is_some_and(Value::is_object), "a listed Backup's metadata: {entry:?}");
            crate::reads::View::Completed(value)
        }
        other => other,
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what} never happened");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn count(path: &Path, sql: &str) -> i64 {
    let conn = open_backup(path).unwrap();
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// A08: a snapshot of a WAL database whose latest commits are still in its
/// WAL (held there by an open connection that never checkpoints) holds
/// them; it is published under the managed name as one standalone DELETE
/// file with no sidecar, passes validation, and keeps the creation
/// generation and logical identity exactly (D11.6), with nothing of the
/// installation's authentication storage in it.
#[test]
fn a_snapshot_holds_committed_wal_content_as_one_standalone_valid_file() {
    let fx = Fixture::new(10);
    fs::create_dir_all(fx.scratch.path.join("authentication")).unwrap();
    fs::write(fx.scratch.path.join("authentication/authority.sqlite3"), b"independent").unwrap();
    let holder = connection(&fx.database);
    holder.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    holder.execute("UPDATE projects SET title = 'in-wal' WHERE id = 7", []).unwrap();
    let wal = fs::metadata(format!("{}-wal", fx.database.display())).unwrap().len();
    assert!(wal > 0, "the commit is in the WAL");

    let engine = engine_with_writer(&fx.database);
    let created = create(&fx, &engine, 1);
    assert_eq!(created["outcome"], "published", "{created}");
    let name = created["filename"].as_str().unwrap().to_owned();
    assert!(is_managed(&name), "{name}");
    assert_eq!(fx.entries(), [name.clone()], "only the Backup: no staging, no sidecar");
    assert!(created["progress"]["total"].as_u64().unwrap() > PAGES_PER_STEP as u64, "several steps");
    assert_eq!(created["warnings"], json!([]));
    assert_eq!(created["size_bytes"].as_u64(), Some(fs::metadata(fx.backups().join(&name)).unwrap().len()));

    let backup = fx.backups().join(&name);
    let header = fs::read(&backup).unwrap();
    assert_eq!((header[18], header[19]), (1, 1), "rollback journal, not WAL");
    assert!(validate(&backup).valid());
    let conn = open_backup(&backup).unwrap();
    let title: String = conn.query_row("SELECT title FROM projects WHERE id = 7", [], |row| row.get(0)).unwrap();
    assert_eq!(title, "in-wal");
    assert_eq!(identity_of(&conn).unwrap(), [Some(GENERATION.to_owned()), Some(IDENTITY.to_owned())]);
    let tables = |c: &Connection| -> Vec<String> {
        let mut s = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        s.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(tables(&conn), tables(&holder), "the application database's tables, nothing else");
    drop(conn);
    assert_eq!(fs::read(fx.scratch.path.join("authentication/authority.sqlite3")).unwrap(), b"independent");
    assert_eq!(identity_of(&holder).unwrap()[1].as_deref(), Some(IDENTITY), "the live identity is unchanged");
    assert_eq!(open_beneath(&fx.scratch.path.join(DIRECTORY)), 0, "every Backup connection closed");
    drop(holder);
    idle(&engine);
}

/// A09: a Backup held between two copy steps (its snapshot begun) neither
/// holds up writer commits of the same and another project, independent
/// reads and writes, nor another Backup, which completes and publishes
/// while it is held. Released, the held Backup publishes the snapshot it
/// began: none of the commits made while it was held.
#[test]
fn a_held_backup_lets_other_work_and_another_backup_progress() {
    let fx = Fixture::new(0);
    let engine = engine_with_writer(&fx.database);
    fx.managed().hold.armed.store(1, AtomicOrdering::SeqCst);
    let held = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    wait_until("the hold", || fx.managed().hold.held.load(AtomicOrdering::SeqCst) > 0);
    assert_eq!(engine.status(held).unwrap().state, JobState::Running);

    // Writer commits through the session's write owner: a category of the
    // same project (7) and of another (8).
    let rename = |submission, project: i64, category: i64, name: &str| {
        let work = Work::Continuation(Box::new(crate::category::management::Managing::new(
            Arc::clone(&fx.composition),
            crate::category::management::grant(project),
        )));
        let id = engine.submit_gated(submission, &crate::category::management::grant(project), work).unwrap().id;
        let token = waiting_token(&engine, id);
        let bytes = json!({ "project": project, "operation": "rename", "category": category, "display_name": name })
            .to_string()
            .into_bytes();
        engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
        terminal(&engine, id)
    };
    let same = rename(2, 7, 40, "Same");
    let other = rename(3, 8, 50, "Cross");
    assert_eq!((same.state, other.state), (JobState::Succeeded, JobState::Succeeded));
    // An independent connection reads and writes meanwhile.
    let independent = connection(&fx.database);
    independent.execute("UPDATE projects SET title = 'after' WHERE id = 7", []).unwrap();
    let read: String = independent.query_row("SELECT display_name FROM project_asset_categories WHERE id = 50", [], |r| r.get(0)).unwrap();
    assert_eq!(read, "Cross");
    // Another Backup completes while the first is still held.
    let second = create(&fx, &engine, 4);
    assert_eq!(second["outcome"], "published", "{second}");
    assert_eq!(engine.status(held).unwrap().state, JobState::Running, "still held");
    let second = fx.backups().join(second["filename"].as_str().unwrap());
    assert_eq!(count(&second, "SELECT count(*) FROM projects WHERE title = 'after'"), 1);

    fx.managed().hold.released.store(true, AtomicOrdering::SeqCst);
    let first = outcome(&terminal(&engine, held));
    assert_eq!(first["outcome"], "published", "{first}");
    let first = fx.backups().join(first["filename"].as_str().unwrap());
    assert_ne!(first, second, "distinct names");
    // The held snapshot predates every commit made while it was held.
    assert_eq!(count(&first, "SELECT count(*) FROM projects WHERE title = 'after'"), 0);
    assert_eq!(count(&first, "SELECT count(*) FROM project_asset_categories WHERE display_name IN ('Same', 'Cross')"), 0);
    assert!(validate(&first).valid() && validate(&second).valid());
    drop(independent);
    idle(&engine);
}

/// A stop (the session's retirement) while a creation is held between copy
/// steps ends it: nothing is published, its staging directory is gone and
/// both its connections are closed.
#[test]
fn a_retired_creation_publishes_nothing_and_closes_its_connections() {
    let fx = Fixture::new(10);
    let engine = engine_with_writer(&fx.database);
    fx.managed().hold.armed.store(1, AtomicOrdering::SeqCst);
    let held = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    wait_until("the hold", || fx.managed().hold.held.load(AtomicOrdering::SeqCst) > 0);
    assert!(fx.entries().iter().any(|name| name.starts_with(STAGING_PREFIX)), "{:?}", fx.entries());
    assert!(open_beneath(&fx.backups()) >= 1, "its destination is open");
    // The source's snapshot is open: a commit after it cannot be
    // checkpointed past it. (SQLite may reuse a descriptor of the same file,
    // so the source is observed by its snapshot, not by descriptors.)
    let other = connection(&fx.database);
    other.execute("UPDATE projects SET title = 'later' WHERE id = 7", []).unwrap();
    let truncate = |conn: &Connection| -> i64 { conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)).unwrap() };
    assert_eq!(truncate(&other), 1, "the held snapshot keeps the WAL");
    engine.shutdown_within(Duration::from_secs(5));
    let done = terminal(&engine, held);
    assert_eq!(outcome(&done)["outcome"], "stopped");
    assert_eq!(fx.entries(), Vec::<String>::new(), "staging removed, nothing published");
    assert_eq!(open_beneath(&fx.backups()), 0, "the destination connection is closed");
    assert_eq!(truncate(&other), 0, "the source's snapshot ended: nothing holds the WAL");
    drop(other);
    idle(&engine);
}

/// Publication never replaces anything: names taken at the same second are
/// passed over for the first free numeric suffix.
#[test]
fn publication_takes_the_first_free_numeric_suffix() {
    let fx = Fixture::new(10);
    fx.managed().ready(true).unwrap();
    let ms = 1_785_000_000_123;
    for suffix in [0, 1] {
        let name = published_name(ms, suffix).unwrap();
        fs::write(fx.backups().join(name), b"other").unwrap();
    }
    let staging = stage(fx.managed()).unwrap();
    fs::write(staging.join(SNAPSHOT), b"snapshot").unwrap();
    let Published::Done { name, warnings, .. } = publish_at(fx.managed(), &staging, ms) else {
        panic!("not published");
    };
    assert_eq!(name, published_name(ms, 2).unwrap());
    assert!(name.ends_with("Z-2.sqlite"), "{name}");
    assert!(warnings.is_empty());
    assert_eq!(fs::read(fx.backups().join(published_name(ms, 0).unwrap())).unwrap(), b"other", "never replaced");
    assert!(!staging.exists());
    assert_eq!(published_name(ms, 0).unwrap(), "creatorcrate-2026-07-25T172000Z.sqlite");
}

/// Historical Backups of an older supported history are valid; a newer or
/// unrecognized history, a missing ledger or initial marker, an empty,
/// corrupt or non-database file, a symbolic link and a directory are
/// invalid, with the application's own messages; validation changes
/// nothing (no sidecar is created).
#[test]
fn validation_accepts_supported_histories_and_refuses_everything_else() {
    let fx = Fixture::new(10);
    let older = fx.historical("creatorcrate-2026-01-01T000000Z.sqlite", &["001_initial.sql", "002_add_completed_status.sql"], 1);
    assert_eq!(validate(&older), Validity::default());
    let newer = fx.historical("creatorcrate-2026-01-02T000000Z.sqlite", &["001_initial.sql", "999_future.sql"], 2);
    assert_eq!(validate(&newer).errors, [message::NEWER]);
    let unmarked = fx.historical("creatorcrate-2026-01-03T000000Z.sqlite", &["002_add_completed_status.sql"], 3);
    assert_eq!(validate(&unmarked).errors, [message::NO_MARKER]);
    let ledgerless = fx.backups().join("creatorcrate-2026-01-04T000000Z.sqlite");
    Connection::open(&ledgerless).unwrap().execute_batch("CREATE TABLE t (x);").unwrap();
    assert_eq!(validate(&ledgerless).errors, [message::NO_LEDGER]);
    let empty = fx.backups().join("creatorcrate-2026-01-05T000000Z.sqlite");
    fs::write(&empty, b"").unwrap();
    assert_eq!(validate(&empty).errors, [message::EMPTY]);
    let garbage = fx.backups().join("creatorcrate-2026-01-06T000000Z.sqlite");
    fs::write(&garbage, vec![7u8; 8192]).unwrap();
    assert!(!validate(&garbage).valid());
    let link = fx.backups().join("creatorcrate-2026-01-07T000000Z.sqlite");
    symlink(&older, &link).unwrap();
    assert_eq!(validate(&link).errors, [message::SYMLINK]);
    let directory = fx.backups().join("creatorcrate-2026-01-08T000000Z.sqlite");
    fs::create_dir(&directory).unwrap();
    assert_eq!(validate(&directory).errors, [message::NOT_FILE]);
    assert_eq!(validate(&fx.backups().join("creatorcrate-2026-01-09T000000Z.sqlite")).errors, [message::MISSING]);
    // A page of the table's tree overwritten: the integrity check fails.
    let corrupt = fx.historical("creatorcrate-2026-01-10T000000Z.sqlite", &["001_initial.sql"], 4);
    let conn = Connection::open(&corrupt).unwrap();
    conn.execute_batch("CREATE TABLE big (x); WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000) INSERT INTO big SELECT randomblob(100) FROM n;")
        .unwrap();
    drop(conn);
    let mut bytes = fs::read(&corrupt).unwrap();
    let page = 4096;
    for byte in &mut bytes[3 * page..3 * page + 64] {
        *byte = 0xFF;
    }
    fs::write(&corrupt, bytes).unwrap();
    assert!(!validate(&corrupt).valid());
    assert!(fx.entries().iter().all(|name| !name.ends_with("-wal") && !name.ends_with("-shm") && !name.ends_with("-journal")), "{:?}", fx.entries());
}

/// Listing (a read): only regular managed files (never links, directories,
/// staging, unrelated names or the live database inside the directory),
/// newest first by modification time, then numeric suffix, in complete
/// bounded pages after a cursor; validity one Backup per read, the live
/// database and vanished names reported absent, never opened.
#[test]
fn listing_is_ordered_complete_paged_and_classified() {
    let fx = Fixture::at("backups/creatorcrate-2020-01-01T000000Z.sqlite", 10);
    let base = ["001_initial.sql"];
    fx.historical("creatorcrate-2026-01-01T000000Z.sqlite", &base, 100);
    fx.historical("creatorcrate-2026-01-01T000000Z-1.sqlite", &base, 100);
    fx.historical("creatorcrate-2026-01-01T000000Z-10.sqlite", &base, 100);
    fx.historical("creatorcrate-2026-01-01T000000Z-2.sqlite", &["001_initial.sql", "999_future.sql"], 100);
    fx.historical("creatorcrate-2026-02-01T000000Z.sqlite", &base, 200);
    fs::write(fx.backups().join("notes.txt"), b"unrelated").unwrap();
    fs::create_dir(fx.backups().join(format!("{STAGING_PREFIX}0011223344556677"))).unwrap();
    fs::create_dir(fx.backups().join("creatorcrate-2026-03-01T000000Z.sqlite")).unwrap();
    symlink(fx.backups().join("notes.txt"), fx.backups().join("creatorcrate-2026-04-01T000000Z.sqlite")).unwrap();

    let expected = [
        "creatorcrate-2026-02-01T000000Z.sqlite",
        "creatorcrate-2026-01-01T000000Z-10.sqlite",
        "creatorcrate-2026-01-01T000000Z-2.sqlite",
        "creatorcrate-2026-01-01T000000Z-1.sqlite",
        "creatorcrate-2026-01-01T000000Z.sqlite",
    ];
    let mut listed = Vec::new();
    let mut after = Value::Null;
    for _ in 0..3 {
        let page = served(&fx, "backup_list", json!({ "limit": 2, "after": after })).unwrap();
        assert_eq!(page["type"], "backup_list");
        assert_eq!(page["total"], 5, "the live database is never listed");
        for entry in page["entries"].as_array().unwrap() {
            listed.push(entry["filename"].as_str().unwrap().to_owned());
        }
        after = page["next"].clone();
        if after.is_null() {
            break;
        }
    }
    assert!(after.is_null(), "the last page names no further cursor");
    assert_eq!(listed, expected);
    let first = served(&fx, "backup_list", json!({ "limit": 100 })).unwrap();
    assert_eq!(first["next"], Value::Null);
    assert_eq!(first["entries"].as_array().unwrap().len(), 5);
    assert_eq!(first["entries"][0]["created_at"], "1970-01-01T00:03:20.000Z");
    assert_eq!(first["entries"][0]["modified_ms"], 200_000);

    let state = |name: &str| served(&fx, "backup_validate", json!({ "filename": name })).unwrap();
    for name in expected {
        let validity = state(name);
        if name == "creatorcrate-2026-01-01T000000Z-2.sqlite" {
            assert_eq!((validity["state"].as_str(), &validity["errors"]), (Some("invalid"), &json!([message::NEWER])));
        } else {
            assert_eq!(validity["state"], "valid", "{validity}");
        }
    }
    assert_eq!(state("creatorcrate-2020-01-01T000000Z.sqlite")["state"], "absent", "the live database is never opened as a Backup");
    assert_eq!(state("creatorcrate-2026-05-01T000000Z.sqlite")["state"], "absent");
    let link = state("creatorcrate-2026-04-01T000000Z.sqlite");
    assert_eq!((link["state"].as_str(), &link["errors"]), (Some("invalid"), &json!([message::SYMLINK])));
    assert!(fx.entries().iter().all(|name| !name.ends_with("-wal") && !name.ends_with("-shm") && !name.ends_with("-journal")), "{:?}", fx.entries());

    for (kind, request) in [
        ("backup_list", json!({})),
        ("backup_list", json!({ "limit": 0 })),
        ("backup_list", json!({ "limit": 101 })),
        ("backup_list", json!({ "limit": 1, "after": { "name": "x.sqlite", "modified_ms": 1 } })),
        ("backup_list", json!({ "limit": 1, "after": 3 })),
        ("backup_validate", json!({})),
        ("backup_validate", json!({ "filename": "../app.db" })),
        ("backup_validate", json!({ "filename": ".creatorcrate-backup-0011223344556677" })),
    ] {
        assert_eq!(served(&fx, kind, request.clone()).map_err(|(code, _)| code), Err("malformed_message"), "{kind} {request}");
    }
}

/// A missing managed directory lists nothing and creates nothing; a
/// managed directory that is a symbolic link is refused, never followed.
#[test]
fn listing_never_creates_or_follows_the_directory() {
    let fx = Fixture::new(10);
    let empty = served(&fx, "backup_list", json!({ "limit": 10 })).unwrap();
    assert_eq!((empty["total"].as_u64(), empty["entries"].as_array().map(Vec::len)), (Some(0), Some(0)));
    assert!(!fx.backups().exists(), "a listing creates nothing");
    let elsewhere = fx.scratch.subdir("elsewhere");
    symlink(&elsewhere, fx.backups()).unwrap();
    assert_eq!(served(&fx, "backup_list", json!({ "limit": 10 })).map_err(|(code, _)| code), Err(READ_FAILED));
    assert_eq!(served(&fx, "backup_validate", json!({ "filename": "creatorcrate-2026-01-01T000000Z.sqlite" })).map_err(|(code, _)| code), Err(READ_FAILED));
}

/// A full page of the longest managed names fits one read result.
#[test]
fn a_full_page_fits_a_read_result() {
    let fx = Fixture::new(10);
    fs::create_dir(fx.backups()).unwrap();
    let stem = "creatorcrate-2026-01-01T000000Z-";
    for n in 0..=PAGE_LIMIT + 1 {
        let digits = format!("{n:0>width$}", width = MAX_NAME_BYTES - stem.len() - EXTENSION.len());
        fs::write(fx.backups().join(format!("{stem}{digits}{EXTENSION}")), b"").unwrap();
    }
    // A page with both cursors: one entry newer, one older.
    let newest = served(&fx, "backup_list", json!({ "limit": 1 })).unwrap()["next"].clone();
    let page = served(&fx, "backup_list", json!({ "limit": PAGE_LIMIT, "after": newest })).unwrap();
    assert_eq!(page["entries"].as_array().unwrap().len(), PAGE_LIMIT);
    assert!(!page["next"].is_null() && !page["previous"].is_null(), "{}", page["total"]);
    let bytes = serde_json::to_vec(&page).unwrap().len() as u64;
    assert!(bytes <= crate::jobs::resources::READ_RESULT_BYTES, "{bytes}");
}

/// Deletion removes exactly the selected managed Backup; it refuses names
/// outside the managed shape (traversal, staging, unrelated), a symbolic
/// link and the live database inside the directory, and reports a missing
/// one as not found; unrelated files survive.
#[test]
fn deletion_removes_only_the_selected_managed_backup() {
    let fx = Fixture::at("backups/creatorcrate-2020-01-01T000000Z.sqlite", 10);
    fx.historical("creatorcrate-2026-01-01T000000Z.sqlite", &["001_initial.sql"], 1);
    fx.historical("creatorcrate-2026-01-02T000000Z.sqlite", &["001_initial.sql"], 2);
    fs::write(fx.backups().join("notes.txt"), b"unrelated").unwrap();
    symlink(fx.backups().join("notes.txt"), fx.backups().join("creatorcrate-2026-04-01T000000Z.sqlite")).unwrap();
    let engine = engine_with_writer(&fx.database);
    let delete = |submission, name: &str| run(&fx, &engine, submission, json!({ "operation": "delete", "filename": name }));

    assert_eq!(delete(1, "creatorcrate-2026-01-01T000000Z.sqlite")["outcome"], "deleted");
    for (submission, name, refusal) in [
        (2, "../app.db", "not_managed"),
        (3, "notes.txt", "not_managed"),
        (4, ".creatorcrate-backup-0011223344556677", "not_managed"),
        (5, "creatorcrate-2026-04-01T000000Z.sqlite", "not_regular"),
        (6, "creatorcrate-2020-01-01T000000Z.sqlite", "active_database"),
    ] {
        let refused = delete(submission, name);
        assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some(refusal)), "{name}");
    }
    assert_eq!(delete(7, "creatorcrate-2026-01-01T000000Z.sqlite")["outcome"], "not_found");
    let mut left = fx.entries();
    left.retain(|name| !name.ends_with("-wal") && !name.ends_with("-shm"));
    assert_eq!(
        left,
        [
            "creatorcrate-2020-01-01T000000Z.sqlite",
            "creatorcrate-2026-01-02T000000Z.sqlite",
            "creatorcrate-2026-04-01T000000Z.sqlite",
            "notes.txt",
        ]
    );
    idle(&engine);
}

/// Retention after a publication keeps the newest `retention` (the new
/// Backup always among them) and deletes the rest oldest first; zero keeps
/// all; a pruning failure leaves the Backup published with a warning.
#[test]
fn retention_prunes_after_publication_and_reports_failures_as_warnings() {
    let fx = Fixture::new(2);
    for (day, seconds) in [(1, 1), (2, 2), (3, 3)] {
        fx.historical(&format!("creatorcrate-2026-01-0{day}T000000Z.sqlite"), &["001_initial.sql"], seconds);
    }
    *fx.managed().hold.fail_removal.lock().unwrap() = Some("creatorcrate-2026-01-02T000000Z.sqlite".to_owned());
    let engine = engine_with_writer(&fx.database);
    let created = create(&fx, &engine, 1);
    assert_eq!(created["outcome"], "published", "{created}");
    assert_eq!(
        created["retention"],
        json!({ "limit": 2, "counted": 4, "pruned": 1, "failed": 1, "unlisted": false, "interrupted": false })
    );
    let name = created["filename"].as_str().unwrap();
    assert_eq!(fx.entries(), ["creatorcrate-2026-01-02T000000Z.sqlite", "creatorcrate-2026-01-03T000000Z.sqlite", name]);
    idle(&engine);

    let fx = Fixture::new(0);
    for day in 1..=3 {
        fx.historical(&format!("creatorcrate-2026-01-0{day}T000000Z.sqlite"), &["001_initial.sql"], day);
    }
    let engine = engine_with_writer(&fx.database);
    let created = create(&fx, &engine, 1);
    assert_eq!(created["retention"]["pruned"], 0);
    assert_eq!(fx.entries().len(), 4, "zero retention keeps every Backup");
    idle(&engine);
}

/// A creation whose managed directory is unusable fails before anything is
/// created, and one whose source is not the session's generation never
/// publishes.
#[test]
fn creation_failures_publish_nothing() {
    let fx = Fixture::new(10);
    fs::write(fx.backups(), b"not a directory").unwrap();
    let engine = engine_with_writer(&fx.database);
    let failed = create(&fx, &engine, 1);
    assert_eq!((failed["outcome"].as_str(), failed["stage"].as_str()), (Some("failed"), Some("snapshot")));
    fs::remove_file(fx.backups()).unwrap();

    connection(&fx.database)
        .execute("UPDATE app_meta SET value = 'ffffffffffffffffffffffffffffffff' WHERE key = ?1", [crate::persistence::GENERATION_KEY])
        .unwrap();
    let mismatch = create(&fx, &engine, 2);
    assert_eq!(mismatch["outcome"], "failed", "{mismatch}");
    assert_eq!(fx.entries(), Vec::<String>::new(), "staging removed, nothing published");
    idle(&engine);
}

#[test]
fn specifications_are_validated() {
    assert_eq!(Request::parse(br#"{"operation":"create"}"#), Ok(Request::Create));
    assert_eq!(
        Request::parse(br#"{"operation":"delete","filename":"creatorcrate-2026-01-01T000000Z-2.sqlite"}"#),
        Ok(Request::Delete { filename: "creatorcrate-2026-01-01T000000Z-2.sqlite".to_owned() })
    );
    for refused in [
        // Listing is a read, never a job.
        br#"{"operation":"list","limit":1}"#.as_slice(),
        br#"{"operation":"delete"}"#,
        br#"{"operation":"restore"}"#,
        br#"[]"#,
    ] {
        assert!(Request::parse(refused).is_err(), "{}", String::from_utf8_lossy(refused));
    }
    assert!(is_managed("creatorcrate-2026-07-29T192447Z.sqlite"));
    assert!(is_managed("creatorcrate-2026-07-29T192447Z-12.sqlite"));
    for name in [
        "creatorcrate-2026-07-29T192447Z-.sqlite",
        "creatorcrate-2026-07-29T19:24:47Z.sqlite",
        "creatorcrate-2026-07-29T192447Z.sqlite-wal",
        ".creatorcrate-backup-00",
        "creatorcrate-2026-07-29T192447Z.sqlite.rollback",
    ] {
        assert!(!is_managed(name), "{name}");
    }
}

/// What a Backup job holds is bounded whatever the directory: one structure
/// reservation covering its names and an open directory stream, released
/// when the job ends.
#[test]
fn the_structure_reservation_is_bounded() {
    let directory = Path::new("/data/app/backups");
    assert!(Backing::structure_bytes(directory) >= 5 * MAX_NAME_BYTES as u64 + DIRECTORY_STREAM_BYTES);
    assert!(Backing::structure_bytes(directory) < 1 << 20);
}

const LARGE: &str = "creatorcrate-2026-01-05T000000Z.sqlite";

/// An ordinary read of the application database, inside its transaction.
fn generation_read() -> crate::reads::Read {
    Box::new(|store: &crate::persistence::Store| Ok(json!({ "generation": store.generation() })))
}

/// Whether a WAL truncation of `conn`'s database was blocked (1) or not (0)
/// at once: without a busy timeout, so a reader is never waited out.
fn truncate(conn: &Connection) -> i64 {
    conn.busy_timeout(Duration::ZERO).unwrap();
    let busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)).unwrap();
    conn.busy_timeout(crate::persistence::BUSY_TIMEOUT).unwrap();
    busy
}

/// The integrity-check observations of an uninterrupted validation of
/// `path`, which must be valid.
fn observations(fx: &Fixture, path: &Path) -> u64 {
    let (hold, _held, _release) = held::Hold::new(&fx.backups(), u64::MAX);
    let observed = Arc::clone(&hold.observed);
    hold.arm();
    assert!(validate(path).valid());
    observed.load(AtomicOrdering::SeqCst)
}

/// R1-F01: with one Backup validation held inside its integrity check, the
/// other Backup reads are accepted only up to `BACKUP_READS` and none is
/// served (the remaining read thread stays ordinary), while ordinary reads
/// queued behind them are served at once and keep the rest of the read
/// capacity. Released, the Backup reads progress one at a time and settle;
/// a completed Backup result awaiting release still counts; every
/// reservation is returned.
#[test]
fn backup_reads_never_take_every_read_thread_or_the_read_capacity() {
    use crate::jobs::resources::{READ_RESULT_BYTES, READS};
    use crate::reads::{BACKUP_READ_THREADS, BACKUP_READS, Refused, View};
    let fx = Fixture::new(0);
    held::large_backup(&fx.backups(), LARGE);
    let (reads, ledger) = read_service(&fx);
    let (hold, held, release) = held::Hold::new(&fx.backups(), 3);
    hold.arm();
    let validate_read = || submit_read(&fx, &reads, "backup_validate", json!({ "filename": LARGE }));
    let mut backups = vec![validate_read().unwrap()];
    held.recv_timeout(WAIT).expect("the first validation held inside its integrity check");
    while backups.len() < BACKUP_READS {
        backups.push(validate_read().unwrap());
    }
    assert_eq!(validate_read(), Err(Refused::Capacity), "Backup admission stays below the read capacity");
    assert_eq!(submit_read(&fx, &reads, "backup_list", json!({ "limit": 1 })), Err(Refused::Capacity));
    assert_eq!(reads.serving(), (1, BACKUP_READ_THREADS), "no other Backup read is served");
    assert_eq!(ledger.in_use(Resource::Reads), Need::new(BACKUP_READS, BACKUP_READS as u64 * READ_RESULT_BYTES));

    // Ordinary reads queued behind the waiting Backup reads are served at
    // once and take the rest of the capacity.
    let mut ordinary = Vec::new();
    while ordinary.len() < READS - BACKUP_READS {
        ordinary.push(reads.submit("read_failed", generation_read()).unwrap());
    }
    for id in &ordinary {
        assert_eq!(answered(&reads, *id), View::Completed(json!({ "generation": GENERATION })));
    }
    for id in &backups {
        assert_eq!(reads.query(*id).unwrap(), View::Pending, "still held or waiting");
    }
    assert_eq!(ledger.in_use(Resource::Reads), Need::new(READS, READS as u64 * READ_RESULT_BYTES));
    assert_eq!(reads.submit("read_failed", generation_read()).map(|_| ()), Err(Refused::Capacity), "the capacity is whole");
    for id in ordinary {
        reads.release(id).unwrap();
    }
    let again = reads.submit("read_failed", generation_read()).unwrap();
    assert!(matches!(answered(&reads, again), View::Completed(_)), "ordinary reads go on while the Backup is held");
    reads.release(again).unwrap();
    assert_eq!(reads.serving(), (1, 1));

    release.send(()).unwrap();
    let valid = json!({ "type": "backup_validate", "filename": LARGE, "state": "valid", "errors": [] });
    for id in &backups {
        assert_eq!(validity_only(answered(&reads, *id)), View::Completed(valid.clone()));
    }
    // Completed results awaiting their release still hold the Backup share.
    assert_eq!(validate_read(), Err(Refused::Capacity));
    reads.release(backups[0]).unwrap();
    let next = validate_read().unwrap();
    assert_eq!(validity_only(answered(&reads, next)), View::Completed(valid));
    reads.release(next).unwrap();
    for id in &backups[1..] {
        reads.release(*id).unwrap();
    }
    assert_eq!(ledger.in_use(Resource::Reads), Need::default());
    reads.retire();
    assert!(reads.join_by(Instant::now() + WAIT) && reads.closed_cleanly());
}

/// R1-F02: a Backup validation held inside its integrity check, and a
/// listing held between its scan steps, hold no read transaction of the
/// live database (a commit made meanwhile is checkpointed and the WAL
/// truncated), unlike an ordinary read, which keeps its snapshot. A Backup
/// read failing unexpectedly is answered with the Backup failure code.
#[test]
fn backup_reads_hold_no_live_database_read_transaction() {
    use crate::reads::View;
    let fx = Fixture::new(0);
    held::large_backup(&fx.backups(), LARGE);
    for second in 0..300 {
        fs::write(fx.backups().join(published_name(1_700_000_000_000 + second * 1000, 0).unwrap()), b"").unwrap();
    }
    let (reads, ledger) = read_service(&fx);
    let other = connection(&fx.database);
    // A read thread first serves an ordinary read, so it keeps a reader open.
    let first = reads.submit("read_failed", generation_read()).unwrap();
    assert!(matches!(answered(&reads, first), View::Completed(_)));
    reads.release(first).unwrap();

    let (hold, held, release) = held::Hold::new(&fx.backups(), 3);
    hold.arm();
    let validation = submit_read(&fx, &reads, "backup_validate", json!({ "filename": LARGE })).unwrap();
    held.recv_timeout(WAIT).unwrap();
    other.execute("UPDATE projects SET title = 'during validation' WHERE id = 7", []).unwrap();
    assert_eq!(truncate(&other), 0, "the held validation keeps no snapshot of the live database");
    release.send(()).unwrap();
    assert_eq!(validity_only(answered(&reads, validation)), View::Completed(json!({ "type": "backup_validate", "filename": LARGE, "state": "valid", "errors": [] })));
    reads.release(validation).unwrap();

    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel();
    *fx.managed().hold.listing.lock().unwrap() = Some((reached_tx, go));
    let listing = submit_read(&fx, &reads, "backup_list", json!({ "limit": PAGE_LIMIT })).unwrap();
    reached.recv_timeout(WAIT).unwrap();
    other.execute("UPDATE projects SET title = 'during listing' WHERE id = 7", []).unwrap();
    assert_eq!(truncate(&other), 0, "the held listing keeps no snapshot of the live database");
    go_tx.send(()).unwrap();
    let View::Completed(page) = answered(&reads, listing) else { panic!("the listing failed") };
    assert_eq!((page["total"].as_u64(), page["entries"].as_array().map(Vec::len)), (Some(301), Some(PAGE_LIMIT)));
    assert!(page["next"].is_object());
    reads.release(listing).unwrap();

    // An ordinary read keeps its transaction and its generation check.
    let (started_tx, started) = std::sync::mpsc::channel();
    let (end_tx, end) = std::sync::mpsc::channel::<()>();
    let ordinary = reads
        .submit(
            "read_failed",
            Box::new(move |store: &crate::persistence::Store| {
                started_tx.send(()).unwrap();
                let _ = end.recv();
                Ok(json!({ "generation": store.generation() }))
            }),
        )
        .unwrap();
    started.recv_timeout(WAIT).unwrap();
    other.execute("UPDATE projects SET title = 'during ordinary' WHERE id = 7", []).unwrap();
    assert_eq!(truncate(&other), 1, "an ordinary read keeps its snapshot");
    end_tx.send(()).unwrap();
    assert_eq!(answered(&reads, ordinary), View::Completed(json!({ "generation": GENERATION })));
    reads.release(ordinary).unwrap();
    assert_eq!(truncate(&other), 0);

    // Unexpected failures of Backup reads carry the Backup failure code.
    let panicked = reads.submit_backup(READ_FAILED, Box::new(|_: &crate::reads::Serving<'_>| panic!("a failing Backup read"))).unwrap();
    assert!(matches!(answered(&reads, panicked), View::Failed(READ_FAILED, _)));
    let oversized = reads
        .submit_backup(READ_FAILED, Box::new(|_: &crate::reads::Serving<'_>| Ok(json!("x".repeat(crate::jobs::resources::READ_RESULT_BYTES as usize)))))
        .unwrap();
    assert!(matches!(answered(&reads, oversized), View::Failed(READ_FAILED, _)));
    reads.release(panicked).unwrap();
    reads.release(oversized).unwrap();
    assert_eq!(ledger.in_use(Resource::Reads), Need::default());
    drop(other);
    reads.retire();
    assert!(reads.join_by(Instant::now() + WAIT) && reads.closed_cleanly());
}

/// R1-F03 on the read service: retirement while a validation is inside its
/// integrity check interrupts it there; its connection is closed, the
/// thread ends at once, the service closes cleanly, and the read is
/// answered as unserved, never as an invalid Backup (the file is valid).
#[test]
fn retirement_interrupts_a_validation_inside_its_integrity_check() {
    use crate::reads::View;
    let fx = Fixture::new(0);
    let path = held::large_backup(&fx.backups(), LARGE);
    let total = observations(&fx, &path);
    assert!(total >= 50, "the integrity check passes many observations: {total}");
    let (reads, ledger) = read_service(&fx);
    let (hold, held, _release) = held::Hold::new(&fx.backups(), total / 2);
    let stopped = Arc::clone(&hold.stopped);
    hold.arm();
    let id = submit_read(&fx, &reads, "backup_validate", json!({ "filename": LARGE })).unwrap();
    held.recv_timeout(WAIT).unwrap();
    assert!(open_beneath(&fx.backups()) >= 1, "the Backup's connection is open");
    let began = Instant::now();
    reads.retire();
    assert!(reads.join_by(began + WAIT));
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(stopped.load(AtomicOrdering::SeqCst), "the integrity check observed the retirement");
    assert!(reads.closed_cleanly());
    assert_eq!(open_beneath(&fx.backups()), 0, "its connection is closed");
    let View::Failed("read_unavailable", _) = reads.query(id).unwrap() else { panic!("not answered as unserved") };
    reads.release(id).unwrap();
    assert_eq!(ledger.in_use(Resource::Reads), Need::default());
    assert!(validate(&path).valid(), "never made or reported invalid");
    // A stop already set is observed before the file is opened.
    let stop = StopSignal::new(Arc::new(std::sync::atomic::AtomicBool::new(true)));
    assert_eq!(check(&path, &stop), Validated { validation: Validation::Interrupted, closed: true });
}

/// R1-F03: retirement during a listing interrupts it between its scan
/// steps; nothing of the partial scan is answered as a listing.
#[test]
fn retirement_interrupts_a_listing_between_its_steps() {
    use crate::reads::View;
    let fx = Fixture::new(0);
    fs::create_dir_all(fx.backups()).unwrap();
    for second in 0..(2 * ENTRIES_PER_STEP as i64) {
        fs::write(fx.backups().join(published_name(1_700_000_000_000 + second * 1000, 0).unwrap()), b"").unwrap();
    }
    let (reads, ledger) = read_service(&fx);
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel();
    *fx.managed().hold.listing.lock().unwrap() = Some((reached_tx, go));
    let id = submit_read(&fx, &reads, "backup_list", json!({ "limit": PAGE_LIMIT })).unwrap();
    reached.recv_timeout(WAIT).unwrap();
    let began = Instant::now();
    reads.retire();
    go_tx.send(()).unwrap();
    assert!(reads.join_by(began + WAIT) && reads.closed_cleanly());
    assert!(began.elapsed() < Duration::from_secs(5));
    let View::Failed("read_unavailable", _) = reads.query(id).unwrap() else { panic!("a partial listing was answered") };
    reads.release(id).unwrap();
    assert_eq!(ledger.in_use(Resource::Reads), Need::default());
    assert_eq!(open_beneath(&fx.backups()), 0, "the directory stream is closed");
}

/// R1-F03 on the engine: the session's retirement while a creation's staged
/// snapshot is inside its integrity check interrupts it there; the
/// validation connection is closed before the staging is removed, nothing
/// is published, the creation ends stopped (not failed validation), and the
/// engine settles with every reservation returned.
#[test]
fn retirement_interrupts_a_staged_validation_and_publishes_nothing() {
    let fx = Fixture::new(10);
    connection(&fx.database)
        .execute_batch(
            "CREATE TABLE backup_test_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             CREATE INDEX backup_test_rows_label ON backup_test_rows (label);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
                 INSERT INTO backup_test_rows (id, label) SELECT i, hex(randomblob(16)) FROM n;",
        )
        .unwrap();
    let engine = engine_with_writer(&fx.database);
    let (hold, held, _release) = held::Hold::new(&fx.backups(), 3);
    let stopped = Arc::clone(&hold.stopped);
    hold.arm();
    let job = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).expect("the staged snapshot's integrity check held");
    assert_eq!(engine.status(job).unwrap().state, JobState::Running);
    assert!(fx.entries().iter().any(|name| name.starts_with(STAGING_PREFIX)), "{:?}", fx.entries());
    assert!(open_beneath(&fx.backups()) >= 1, "the validation connection is open");
    let began = Instant::now();
    engine.shutdown_within(Duration::from_secs(5));
    let done = terminal(&engine, job);
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(stopped.load(AtomicOrdering::SeqCst), "the integrity check observed the stop");
    let outcome = outcome(&done);
    assert_eq!(outcome["outcome"], "stopped", "{outcome}");
    assert!(outcome["errors"].as_array().is_none_or(Vec::is_empty), "never reported invalid: {outcome}");
    assert_eq!(fx.entries(), Vec::<String>::new(), "staging removed, nothing published");
    assert_eq!(open_beneath(&fx.backups()), 0, "the validation connection is closed");
    idle(&engine);
}

/// Enough committed rows and an index that a staged snapshot's integrity
/// check passes many progress observations, so it can be held inside it.
fn enlarge(fx: &Fixture) {
    connection(&fx.database)
        .execute_batch(
            "CREATE TABLE backup_test_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             CREATE INDEX backup_test_rows_label ON backup_test_rows (label);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
                 INSERT INTO backup_test_rows (id, label) SELECT i, hex(randomblob(16)) FROM n;",
        )
        .unwrap();
}

/// A gated engine of `slots` execution slots with the session's write owner
/// over `database`, keeping every terminal record a test reads.
fn slotted_engine(database: &Path, slots: usize) -> Arc<Engine> {
    let engine = Arc::new(
        Engine::new(crate::jobs::Limits {
            execution_threads: slots,
            retained_terminal: 100_000,
            specification_bytes: 1 << 20,
            affected_paths: 100,
            ..crate::jobs::Limits::QUALIFICATION
        })
        .unwrap(),
    );
    engine.start_writer(database, GENERATION).unwrap();
    engine
}

fn copied(fx: &Fixture) -> usize {
    fx.managed().hold.copied.load(AtomicOrdering::SeqCst)
}

fn validated_order(fx: &Fixture) -> Vec<PathBuf> {
    fx.managed().hold.validated_order.lock().unwrap().clone()
}

fn copied_order(fx: &Fixture) -> Vec<PathBuf> {
    fx.managed().hold.copied_order.lock().unwrap().clone()
}

/// Submits a creation and waits until its copy has completed, so that it
/// then waits for its staged validation eligibility.
fn copy_one(fx: &Fixture, engine: &Engine, submission: u64) -> u64 {
    let before = copied(fx);
    let job = submit(fx, engine, submission, json!({ "operation": "create" }));
    wait_until("the creation's copy", || copied(fx) > before);
    job
}

/// Once the engine has settled, nothing stays reserved in any dimension of
/// its ledger: every staged validation eligibility and every unit the
/// creations held were given back.
fn ledger_settled(engine: &Engine) {
    for resource in Resource::ALL {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
}

/// L4-WP3-D03 on an engine of `slots` execution slots: as many creations as
/// may validate at once are held inside their staged integrity checks; more
/// creations complete their copies and wait for eligibility holding no
/// slot; unrelated work and another snapshot's copy complete meanwhile.
/// Released while unrelated jobs keep arriving, every waiting validation is
/// served in the order the copies completed, every creation publishes a
/// valid Backup, and nothing stays reserved, staged or open.
fn staged_validations_leave_execution_to_other_work(slots: usize) {
    let fx = Fixture::new(0);
    enlarge(&fx);
    let engine = slotted_engine(&fx.database, slots);
    let eligible = crate::jobs::staged_validations(slots);
    assert!((1..slots).contains(&eligible), "{slots} slots");
    assert_eq!(engine.resources().capacities().get(Resource::StagedValidations).total.count, eligible);

    let (mut releases, mut jobs) = (Vec::new(), Vec::new());
    for n in 0..eligible {
        let (hold, held, release) = held::Hold::new(&fx.backups(), 3);
        hold.arm();
        jobs.push(submit(&fx, &engine, n as u64 + 1, json!({ "operation": "create" })));
        held.recv_timeout(WAIT).expect("held inside its staged integrity check");
        releases.push(release);
    }
    let waiting = [copy_one(&fx, &engine, 100), copy_one(&fx, &engine, 101)];
    wait_until("only the held validations occupy slots", || engine.slots_in_use() == eligible);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(engine.resources().in_use(Resource::StagedValidations).count, eligible);
    assert_eq!(engine.slots_in_use(), eligible, "waiting validations hold no execution slot");
    assert_eq!(validated_order(&fx).len(), eligible, "no further validation began");
    for job in waiting {
        assert_eq!(engine.status(job).unwrap().state, JobState::Running);
    }
    eprintln!(
        "L4-WP3-D03 slots {slots}: validations held {eligible}, waiting {}, slots in use {}",
        waiting.len(),
        engine.slots_in_use()
    );

    // Unrelated work, as many jobs as slots, of distinct projects.
    for n in 0..slots {
        let id = engine.submit(200 + n as u64, &format!("unrelated-{n}"), Work::Test(Box::new(|_| Ok(())))).unwrap().id;
        assert_eq!(terminal(&engine, id).state, JobState::Succeeded, "unrelated job {n} while validations are held");
    }
    // A concurrent snapshot creation copies its snapshot meanwhile.
    let concurrent = copy_one(&fx, &engine, 300);
    assert_eq!(validated_order(&fx).len(), eligible);

    // Competing eligible work keeps arriving while the validations progress.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let feeder = {
        let (engine, stop) = (Arc::clone(&engine), Arc::clone(&stop));
        std::thread::spawn(move || {
            let (mut submission, mut admitted) = (1_000u64, 0u64);
            while !stop.load(AtomicOrdering::SeqCst) {
                submission += 1;
                let project = format!("feed-{}", submission % 3);
                if engine.submit(submission, &project, Work::Test(Box::new(|_| Ok(())))).is_ok() {
                    admitted += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            admitted
        })
    };
    for release in releases {
        release.send(()).unwrap();
    }
    for job in jobs.iter().chain(&waiting).chain([&concurrent]) {
        let done = outcome(&terminal(&engine, *job));
        assert_eq!(done["outcome"], "published", "{done}");
        assert!(validate(&fx.backups().join(done["filename"].as_str().unwrap())).valid());
    }
    stop.store(true, AtomicOrdering::SeqCst);
    let fed = feeder.join().unwrap();
    assert!(fed > 0, "competing work was admitted");
    let (copies, validations) = (copied_order(&fx), validated_order(&fx));
    assert_eq!(validations.len(), copies.len(), "every waiting validation began: none starved");
    if eligible == 1 {
        // One validation at a time: each grant follows the previous check, so
        // the order they began is the order they were granted.
        assert_eq!(validations, copies, "waiting validations are served oldest first");
    } else {
        let (mut began, mut queued) = (validations[eligible..].to_vec(), copies[eligible..].to_vec());
        began.sort();
        queued.sort();
        assert_eq!(began, queued);
    }
    eprintln!("L4-WP3-D03 slots {slots}: released; {} creations published, {fed} competing jobs admitted meanwhile", copies.len());
    assert_eq!(engine.resources().in_use(Resource::StagedValidations), Need::default());
    assert!(fx.entries().iter().all(|name| is_managed(name)), "no staging remains: {:?}", fx.entries());
    assert_eq!(open_beneath(&fx.backups()), 0);
    idle(&engine);
    ledger_settled(&engine);
}

#[test]
fn staged_validations_leave_a_slot_to_other_work_with_two_slots() {
    staged_validations_leave_execution_to_other_work(2);
}

#[test]
fn staged_validations_leave_a_slot_to_other_work_with_three_slots() {
    staged_validations_leave_execution_to_other_work(3);
}

#[test]
fn staged_validations_leave_a_slot_to_other_work_with_four_slots() {
    staged_validations_leave_execution_to_other_work(4);
}

/// L4-WP3-D03 under retirement: one validation is inside its integrity
/// check and another waits for eligibility; the session's retirement
/// interrupts the first and ends the second's wait. Both end stopped and
/// unpublished, both staging directories are removed, every connection is
/// closed and no eligibility stays held.
#[test]
fn retirement_ends_validations_in_progress_and_awaiting_eligibility() {
    let fx = Fixture::new(10);
    enlarge(&fx);
    let engine = engine_with_writer(&fx.database);
    let (hold, held, _release) = held::Hold::new(&fx.backups(), 3);
    let stopped = Arc::clone(&hold.stopped);
    hold.arm();
    let active = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).expect("held inside its staged integrity check");
    let waiting = copy_one(&fx, &engine, 2);
    wait_until("the waiting copy's step returned", || engine.slots_in_use() == 1);
    assert_eq!(fx.entries().iter().filter(|name| name.starts_with(STAGING_PREFIX)).count(), 2);
    let began = Instant::now();
    engine.shutdown_within(Duration::from_secs(5));
    let (active, waiting) = (terminal(&engine, active), terminal(&engine, waiting));
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(stopped.load(AtomicOrdering::SeqCst), "the active check observed the stop");
    for done in [outcome(&active), outcome(&waiting)] {
        assert_eq!(done["outcome"], "stopped", "{done}");
        assert!(done["errors"].as_array().is_none_or(Vec::is_empty), "never reported invalid: {done}");
    }
    assert_eq!(validated_order(&fx).len(), 1, "the waiting validation never began");
    assert_eq!(fx.entries(), Vec::<String>::new(), "both stagings removed, nothing published");
    assert_eq!(open_beneath(&fx.backups()), 0);
    idle(&engine);
    ledger_settled(&engine);
}

/// A creation cancelled while it waits for its validation eligibility ends
/// stopped, its staging removed, without affecting the validation in
/// progress, which then publishes.
#[test]
fn a_cancelled_waiting_validation_discards_only_its_own_snapshot() {
    let fx = Fixture::new(0);
    enlarge(&fx);
    let engine = engine_with_writer(&fx.database);
    let (hold, held, release) = held::Hold::new(&fx.backups(), 3);
    hold.arm();
    let active = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).expect("held inside its staged integrity check");
    let waiting = copy_one(&fx, &engine, 2);
    engine.cancel(waiting).unwrap();
    assert_eq!(outcome(&terminal(&engine, waiting))["outcome"], "stopped");
    assert_eq!(fx.entries().iter().filter(|name| name.starts_with(STAGING_PREFIX)).count(), 1, "{:?}", fx.entries());
    assert_eq!(engine.resources().in_use(Resource::StagedValidations).count, 1, "the active validation keeps its own");
    release.send(()).unwrap();
    let done = outcome(&terminal(&engine, active));
    assert_eq!(done["outcome"], "published", "{done}");
    assert_eq!(fx.entries(), vec![done["filename"].as_str().unwrap().to_owned()]);
    assert_eq!(validated_order(&fx).len(), 1);
    idle(&engine);
    ledger_settled(&engine);
}

/// A creation cancelled inside its staged integrity check ends stopped,
/// never reported invalid, its staging removed and its connection closed;
/// its eligibility passes to the creation waiting behind it, which then
/// validates and publishes.
#[test]
fn a_cancelled_active_validation_passes_its_eligibility_on() {
    let fx = Fixture::new(0);
    enlarge(&fx);
    let engine = engine_with_writer(&fx.database);
    assert_eq!(engine.resources().capacities().get(Resource::StagedValidations).total.count, 1);
    let (hold, held, _release) = held::Hold::new(&fx.backups(), 3);
    let stopped = Arc::clone(&hold.stopped);
    hold.arm();
    let active = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).expect("held inside its staged integrity check");
    let waiting = copy_one(&fx, &engine, 2);
    wait_until("the waiting copy's step returned", || engine.slots_in_use() == 1);
    assert_eq!(validated_order(&fx).len(), 1, "the waiting validation has not begun");
    engine.cancel(active).unwrap();
    let cancelled = outcome(&terminal(&engine, active));
    assert!(stopped.load(AtomicOrdering::SeqCst), "the active check observed the stop");
    assert_eq!(cancelled["outcome"], "stopped", "{cancelled}");
    assert!(cancelled["errors"].as_array().is_none_or(Vec::is_empty), "never reported invalid: {cancelled}");
    let done = outcome(&terminal(&engine, waiting));
    assert_eq!(done["outcome"], "published", "{done}");
    assert_eq!(validated_order(&fx).len(), 2, "the waiting validation began once eligible");
    assert_eq!(fx.entries(), vec![done["filename"].as_str().unwrap().to_owned()]);
    assert!(validate(&fx.backups().join(done["filename"].as_str().unwrap())).valid());
    assert_eq!(open_beneath(&fx.backups()), 0);
    idle(&engine);
    ledger_settled(&engine);
}

/// MS-D03-R4: an engine of a single execution slot (a test configuration;
/// no supported composition configures one) still validates and publishes,
/// so no validation is ever permanently ineligible; other work runs after.
#[test]
fn a_single_slot_engine_still_validates_and_publishes() {
    let fx = Fixture::new(0);
    let engine = slotted_engine(&fx.database, 1);
    assert_eq!(engine.resources().capacities().get(Resource::StagedValidations).total.count, 1);
    let done = create(&fx, &engine, 1);
    assert_eq!(done["outcome"], "published", "{done}");
    let unrelated = engine.submit(2, "unrelated", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    assert_eq!(terminal(&engine, unrelated).state, JobState::Succeeded);
    idle(&engine);
    ledger_settled(&engine);
}

/// A staged validation that could never be scheduled (no staged validation
/// capacity at all) fails the creation's validation stage and discards its
/// snapshot, unpublished.
#[test]
fn an_unschedulable_validation_discards_its_snapshot() {
    let fx = Fixture::new(0);
    let limits = crate::jobs::Limits { specification_bytes: 1 << 20, affected_paths: 100, ..crate::jobs::Limits::QUALIFICATION };
    let capacities = crate::jobs::capacities(&limits).with(Resource::StagedValidations, crate::jobs::resources::Capacity::counted(0, 0));
    let engine = Engine::with_capacities(limits, Arc::new(Instant::now), capacities).unwrap();
    engine.start_writer(&fx.database, GENERATION).unwrap();
    let done = create(&fx, &engine, 1);
    assert_eq!((done["outcome"].as_str(), done["stage"].as_str()), (Some("failed"), Some("validation")), "{done}");
    assert_eq!(fx.entries(), Vec::<String>::new(), "staging removed, nothing published");
    idle(&engine);
    ledger_settled(&engine);
}

/// L4-WP3-D03 on a failing staged validation: `alter` changes a creation's
/// staged snapshot once its validation eligibility has been granted, just
/// before its integrity check, and the creation is then held there, its
/// eligibility and slot taken, while a second creation waits for
/// eligibility behind it and unrelated work runs. Released, its check runs
/// (never interrupted), the creation fails at its validation stage,
/// publishes nothing and removes its staging; the eligibility passes to the
/// waiting creation, which validates and publishes; unrelated work still
/// runs; every connection is closed and nothing stays reserved. Returns the
/// failed creation's outcome.
fn a_failing_staged_validation_settles(alter: impl FnOnce(&Path) + Send + 'static) -> Value {
    let fx = Fixture::new(0);
    enlarge(&fx);
    let engine = engine_with_writer(&fx.database);
    assert_eq!(engine.resources().capacities().get(Resource::StagedValidations).total.count, 1);
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    *fx.managed().hold.staged.lock().unwrap() = Some(Box::new(move |snapshot: &Path| {
        alter(snapshot);
        let _ = reached_tx.send(());
        let _ = released.recv_timeout(WAIT);
    }));
    let failing = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    reached.recv_timeout(WAIT).expect("altered once eligible, before its check");
    assert_eq!(validated_order(&fx).len(), 1);
    assert_eq!(engine.resources().in_use(Resource::StagedValidations).count, 1, "its eligibility is held");
    let waiting = copy_one(&fx, &engine, 2);
    wait_until("the waiting copy's step returned", || engine.slots_in_use() == 1);
    assert_eq!(validated_order(&fx).len(), 1, "the waiting validation has not begun");
    let during = engine.submit(3, "unrelated-during", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    assert_eq!(terminal(&engine, during).state, JobState::Succeeded, "unrelated work while the validation is held");

    release.send(()).unwrap();
    let failed = outcome(&terminal(&engine, failing));
    assert_eq!((failed["outcome"].as_str(), failed["stage"].as_str()), (Some("failed"), Some("validation")), "{failed}");
    assert!(failed["filename"].is_null(), "nothing published: {failed}");
    let done = outcome(&terminal(&engine, waiting));
    assert_eq!(done["outcome"], "published", "{done}");
    assert_eq!(validated_order(&fx).len(), 2, "the waiting validation began once eligible");
    let name = done["filename"].as_str().unwrap();
    assert!(validate(&fx.backups().join(name)).valid());
    assert_eq!(fx.entries(), vec![name.to_owned()], "the failed staging removed, only the later Backup published");
    assert_eq!(open_beneath(&fx.backups()), 0, "every validation connection is closed");
    let after = engine.submit(4, "unrelated-after", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    assert_eq!(terminal(&engine, after).state, JobState::Succeeded);
    idle(&engine);
    ledger_settled(&engine);
    failed
}

/// Sets the definition of the staged snapshot's index
/// `backup_test_rows_label` to `sql`, its stored entries unchanged.
fn redefine_index(snapshot: &Path, sql: &str) {
    let conn = Connection::open(snapshot).unwrap();
    conn.execute_batch("PRAGMA writable_schema = ON;").unwrap();
    assert_eq!(conn.execute("UPDATE sqlite_master SET sql = ?1 WHERE name = 'backup_test_rows_label'", [sql]).unwrap(), 1);
    conn.execute_batch("PRAGMA writable_schema = OFF;").unwrap();
    conn.close().unwrap();
}

/// A staged snapshot whose integrity check fails after its eligibility was
/// granted is reported invalid by that check and discarded unpublished. One
/// row's label is changed while its index, briefly partial, excludes it, so
/// the restored index keeps that row's old entry: the complete check finds
/// exactly that row missing from the index.
#[test]
fn a_staged_integrity_failure_after_eligibility_settles_and_publishes_nothing() {
    let failed = a_failing_staged_validation_settles(|snapshot| {
        let index = "CREATE INDEX backup_test_rows_label ON backup_test_rows (label)";
        redefine_index(snapshot, &format!("{index} WHERE id <> 1"));
        let conn = Connection::open(snapshot).unwrap();
        assert_eq!(conn.execute("UPDATE backup_test_rows SET label = 'altered' WHERE id = 1", []).unwrap(), 1);
        conn.close().unwrap();
        redefine_index(snapshot, index);
    });
    assert_eq!(failed["errors"], json!([message::INTEGRITY]), "{failed}");
    assert_eq!(failed["failure"], "the snapshot failed validation and was discarded", "{failed}");
}

/// A structurally valid staged snapshot carrying another creation generation
/// or logical identity than the source snapshot it was copied from fails
/// the carried identity comparison after its check and is discarded
/// unpublished (D11.6: nothing is enrolled, regenerated or rotated).
#[test]
fn a_staged_snapshot_carrying_another_generation_or_identity_settles_and_publishes_nothing() {
    // A generation is only ever another 128-bit value (the live schema's
    // trigger, which the snapshot carries, refuses any other).
    for (key, other) in [(IDENTITY_KEYS[0], "0f1e2d3c4b5a69788796a5b4c3d2e1f0"), (IDENTITY_KEYS[1], "ffeeddccbbaa99887766554433221100")] {
        let failed = a_failing_staged_validation_settles(move |snapshot| {
            let conn = Connection::open(snapshot).unwrap();
            assert_eq!(conn.execute("UPDATE app_meta SET value = ?2 WHERE key = ?1", params![key, other]).unwrap(), 1, "{key}");
            // Checked directly: `validate` would take the hold armed for the
            // creation's own check.
            assert_eq!(conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0)).unwrap(), "ok");
            conn.close().unwrap();
        });
        assert!(failed["errors"].as_array().is_some_and(Vec::is_empty), "{key}: {failed}");
        assert_eq!(failed["failure"], "the snapshot does not carry the source's generation and identity", "{key}: {failed}");
    }
}

/// Writes an empty managed entry `name` modified at `seconds`.
fn entry_at(fx: &Fixture, name: &str, seconds: i64) {
    fs::create_dir_all(fx.backups()).unwrap();
    let path = fx.backups().join(name);
    fs::write(&path, b"").unwrap();
    set_mtime(&path, seconds);
}

fn names(page: &Value) -> Vec<String> {
    page["entries"].as_array().unwrap().iter().map(|entry| entry["filename"].as_str().unwrap().to_owned()).collect()
}

/// L4-WP3-D04: a listing pages forward with `after` and back with `before`,
/// each page at most its limit, newest first in the application's order
/// (equal modification times by numeric suffix); traversing either way
/// yields every entry once; the counts place every page in the whole
/// listing; an empty page (its cursor beyond every entry) still counts what
/// exists; a cursor whose entry vanished still positions the page; both
/// cursors at once are refused.
#[test]
fn listing_pages_both_ways_and_counts_what_lies_beyond() {
    let fx = Fixture::new(0);
    entry_at(&fx, "creatorcrate-2026-03-01T000000Z.sqlite", 300);
    entry_at(&fx, "creatorcrate-2026-02-01T000000Z.sqlite", 200);
    entry_at(&fx, "creatorcrate-2026-02-01T000000Z-1.sqlite", 200);
    for suffix in ["", "-1", "-2", "-3", "-10"] {
        entry_at(&fx, &format!("creatorcrate-2026-01-01T000000Z{suffix}.sqlite"), 100);
    }
    entry_at(&fx, "creatorcrate-2025-12-01T000000Z.sqlite", 50);
    fs::write(fx.backups().join("unrelated.txt"), b"x").unwrap();
    let expected = [
        "creatorcrate-2026-03-01T000000Z.sqlite",
        "creatorcrate-2026-02-01T000000Z-1.sqlite",
        "creatorcrate-2026-02-01T000000Z.sqlite",
        "creatorcrate-2026-01-01T000000Z-10.sqlite",
        "creatorcrate-2026-01-01T000000Z-3.sqlite",
        "creatorcrate-2026-01-01T000000Z-2.sqlite",
        "creatorcrate-2026-01-01T000000Z-1.sqlite",
        "creatorcrate-2026-01-01T000000Z.sqlite",
        "creatorcrate-2025-12-01T000000Z.sqlite",
    ];
    let total = expected.len() as u64;
    let consistent = |page: &Value, first: usize| {
        let listed = names(page);
        assert_eq!(listed[..], expected[first..first + listed.len()], "{page}");
        assert_eq!((page["total"].as_u64(), page["newer"].as_u64()), (Some(total), Some(first as u64)), "{page}");
        assert_eq!(page["older"].as_u64(), Some(total - first as u64 - listed.len() as u64), "{page}");
    };

    let (mut forward, mut after, mut first) = (Vec::new(), Value::Null, 0);
    loop {
        let page = served(&fx, "backup_list", json!({ "limit": 2, "after": after })).unwrap();
        consistent(&page, first);
        assert!(names(&page).len() <= 2);
        first += names(&page).len();
        forward.extend(names(&page));
        after = page["next"].clone();
        if after.is_null() {
            break;
        }
    }
    assert_eq!(forward, expected, "forward: every entry once, in order");

    let last = served(&fx, "backup_list", json!({ "limit": 2, "after": { "name": expected[6], "modified_ms": 100_000 } })).unwrap();
    consistent(&last, 7);
    let (mut backward, mut before, mut page) = (names(&last), last["previous"].clone(), last);
    while !before.is_null() {
        page = served(&fx, "backup_list", json!({ "limit": 2, "before": before })).unwrap();
        let newer = page["newer"].as_u64().unwrap() as usize;
        consistent(&page, newer);
        if newer > 0 {
            assert_eq!(names(&page).len(), 2, "a page short of its limit is the newest");
        }
        backward.splice(0..0, names(&page));
        before = page["previous"].clone();
    }
    assert_eq!(backward, expected, "backward: every entry once, in order");
    assert_eq!(page["previous"], Value::Null);

    let oldest = served(&fx, "backup_list", json!({ "limit": 2, "after": { "name": expected[8], "modified_ms": 50_000 } })).unwrap();
    assert_eq!(
        (names(&oldest).len(), oldest["newer"].as_u64(), oldest["older"].as_u64(), &oldest["next"], &oldest["previous"]),
        (0, Some(total), Some(0), &Value::Null, &Value::Null)
    );
    let newest = served(&fx, "backup_list", json!({ "limit": 2, "before": { "name": expected[0], "modified_ms": 300_000 } })).unwrap();
    assert_eq!((names(&newest).len(), newest["newer"].as_u64(), newest["older"].as_u64()), (0, Some(0), Some(total)));
    let vanished = served(&fx, "backup_list", json!({ "limit": 2, "after": { "name": "creatorcrate-2026-02-15T000000Z.sqlite", "modified_ms": 250_000 } }))
        .unwrap();
    consistent(&vanished, 1);
    let both = json!({ "limit": 2, "after": { "name": expected[0], "modified_ms": 300_000 }, "before": { "name": expected[8], "modified_ms": 50_000 } });
    assert_eq!(served(&fx, "backup_list", both).map_err(|(code, _)| code), Err("malformed_message"));
    assert_eq!(fs::read(fx.backups().join("unrelated.txt")).unwrap(), b"x");
}

/// L4-WP3-D04: however many Backups the directory holds, one page holds at
/// most its limit plus the one entry it is about to leave out, in either
/// direction; the counts still cover every entry.
#[test]
fn a_listing_page_holds_a_bounded_number_of_entries() {
    let fx = Fixture::new(0);
    let entries = 1_000;
    for n in 0..entries {
        entry_at(&fx, &format!("creatorcrate-2026-01-01T000000Z-{n}.sqlite"), 1_000 + n % 97);
    }
    let middle = served(&fx, "backup_list", json!({ "limit": PAGE_LIMIT })).unwrap()["next"].clone();
    assert!(!middle.is_null());
    for request in [
        json!({ "limit": 5 }),
        json!({ "limit": 5, "after": middle }),
        json!({ "limit": 5, "before": middle }),
        json!({ "limit": PAGE_LIMIT }),
    ] {
        fx.managed().hold.listing_peak.store(0, AtomicOrdering::SeqCst);
        let page = served(&fx, "backup_list", request.clone()).unwrap();
        let limit = request["limit"].as_u64().unwrap() as usize;
        let peak = fx.managed().hold.listing_peak.load(AtomicOrdering::SeqCst);
        assert!(peak <= limit + 1, "{request}: {peak} entries held at once");
        assert_eq!(page["total"].as_u64(), Some(entries as u64));
        let counted = page["newer"].as_u64().unwrap() + page["older"].as_u64().unwrap() + names(&page).len() as u64;
        assert_eq!(counted, entries as u64, "{request}");
        eprintln!("C2-D04 directory of {entries}: {request} held at most {peak} entries");
    }
}

/// L4-WP3-D04: one selected Backup is found by its own validity read, which
/// carries the listing metadata of an entry a listing presents and nothing
/// for anything a listing never presents.
#[test]
fn a_selected_backup_is_found_by_its_own_validity_read() {
    let fx = Fixture::at("backups/creatorcrate-2020-01-01T000000Z.sqlite", 10);
    fx.historical("creatorcrate-2026-01-01T000000Z.sqlite", &["001_initial.sql"], 100);
    fx.historical("creatorcrate-2026-02-01T000000Z.sqlite", &["001_initial.sql", "999_future.sql"], 200);
    fs::write(fx.backups().join("notes.txt"), b"unrelated").unwrap();
    symlink(fx.backups().join("notes.txt"), fx.backups().join("creatorcrate-2026-04-01T000000Z.sqlite")).unwrap();
    let listing = served(&fx, "backup_list", json!({ "limit": 10 })).unwrap();
    let state = |name: &str| served(&fx, "backup_validate", json!({ "filename": name })).unwrap();
    let valid = state("creatorcrate-2026-01-01T000000Z.sqlite");
    assert_eq!(valid["state"], "valid");
    assert_eq!(valid["entry"], listing["entries"][1], "the same metadata as its listing entry");
    let invalid = state("creatorcrate-2026-02-01T000000Z.sqlite");
    assert_eq!((invalid["state"].as_str(), &invalid["entry"]), (Some("invalid"), &listing["entries"][0]));
    let link = state("creatorcrate-2026-04-01T000000Z.sqlite");
    assert_eq!((link["state"].as_str(), &link["entry"]), (Some("invalid"), &Value::Null), "never listed, never found");
    for absent in ["creatorcrate-2020-01-01T000000Z.sqlite", "creatorcrate-2026-05-01T000000Z.sqlite"] {
        let answer = state(absent);
        assert_eq!((answer["state"].as_str(), &answer["entry"]), (Some("absent"), &Value::Null), "{absent}");
    }
    assert_eq!(fs::read(fx.backups().join("notes.txt")).unwrap(), b"unrelated");
}
