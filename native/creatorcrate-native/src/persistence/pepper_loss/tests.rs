//! The application database side of the irrecoverable-pepper replacement
//! against real databases of every `migrations/*.sql` and the native
//! schema: authoritative, non-mutating examination (identity, journal
//! objects, holders, header, schema), the refusal of every unresolved or
//! unsupported journal condition with the database preserved byte for byte,
//! the discriminating stale-main-file case, the aggregate accounting,
//! population digests that distinguish equal-count populations, and the
//! linear keyset closure (one full verification before and after the sweep,
//! cursor-bounded pages, interruption, uncertain commits, prior closures,
//! settlement of the attempt's own pending log, and unsettled closure).

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const EARLIER: &str = "00000000000000000000000000000001";
const CLOSABLE: &str = DATABASE_MODEL_TYPES[0];

/// The descriptor table read directly, and an optional simulated holder.
struct Probe {
    holder: Option<&'static str>,
    extra: usize,
}

const FREE: Probe = Probe { holder: None, extra: 0 };

impl Custody for Probe {
    fn refuse_holders(&self, _: &Path) -> Result<(), Refusal> {
        self.holder.map_or(Ok(()), |holder| Err(Refusal::Holder(holder.to_owned())))
    }

    fn descriptors(&self, id: DatabaseId) -> Result<usize, String> {
        let mut count = self.extra;
        for entry in std::fs::read_dir("/proc/self/fd").map_err(|error| error.to_string())? {
            let Ok(entry) = entry else { continue };
            if let Ok(meta) = std::fs::metadata(entry.path()) {
                if (meta.dev(), meta.ino()) == (id.device, id.inode) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }
}

/// The logical identity the test databases are enrolled with.
const IDENTITY: &str = "c2c2c2c20123456789abcdefc2c2c2c2";
/// Another logical identity: an independently established database.
const OTHER: &str = "0e0e0e0e0123456789abcdef0e0e0e0e";
const NOW: i64 = 2_000_000_000_000;

fn identity() -> DatabaseIdentity {
    DatabaseIdentity::parse(IDENTITY).unwrap()
}

fn other() -> DatabaseIdentity {
    DatabaseIdentity::parse(OTHER).unwrap()
}

/// A database established as an existing installation's is (no logical
/// identity).
fn unidentified(scratch: &Scratch) -> PathBuf {
    application_database(scratch, "app.db", Some(EFFECTS_SQL))
}

/// Enrolls `identity` through the enrollment facility.
fn enroll_as(path: &Path, identity: DatabaseIdentity) {
    let examined = examine(path, NOW, &FREE, false).unwrap();
    enroll(path, &examined, identity, &FREE, NOW).unwrap();
}

/// A database holding [`IDENTITY`].
fn database(scratch: &Scratch) -> PathBuf {
    let path = unidentified(scratch);
    enroll_as(&path, identity());
    path
}

/// The logical identity's standing as examined.
fn standing(path: &Path) -> Standing {
    examine(path, NOW, &FREE, false).unwrap().identity()
}

/// Every table's rows, as SQLite renders them, table by table.
fn contents(path: &Path) -> Vec<(String, Vec<String>)> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let dump = tables
        .into_iter()
        .map(|table| {
            let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let width = statement.column_count();
            let mut rows: Vec<String> = statement
                .query_map([], |row| {
                    Ok((0..width)
                        .map(|index| match row.get_ref(index).unwrap() {
                            rusqlite::types::ValueRef::Null => "NULL".to_owned(),
                            rusqlite::types::ValueRef::Integer(value) => value.to_string(),
                            rusqlite::types::ValueRef::Real(value) => value.to_string(),
                            rusqlite::types::ValueRef::Text(value) => String::from_utf8_lossy(value).into_owned(),
                            rusqlite::types::ValueRef::Blob(value) => format!("x'{}'", value.iter().map(|b| format!("{b:02x}")).collect::<String>()),
                        })
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            rows.sort();
            (table, rows)
        })
        .collect();
    conn.close().unwrap();
    dump
}

fn id(n: u64) -> String {
    format!("{n:032x}")
}

/// One creation operation through the ledger's own legal transitions.
fn row(conn: &Connection, n: u64, generation: &str, kind: &str, state: &str) {
    conn.execute(
        "INSERT INTO creation_operations (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'books', 'issued', 1000, 9000000000000, 1000)",
        params![id(n), generation, OWNER, kind],
    )
    .unwrap();
    if state == "issued" {
        return;
    }
    conn.execute(
        "UPDATE creation_operations SET state = 'accepted', fingerprint_version = 1, payload_fingerprint = ?2, accepted_at = 1001, updated_at = 1001 WHERE operation_id = ?1",
        params![id(n), FP],
    )
    .unwrap();
    let terminal = match state {
        "accepted" => return,
        "committed" => "state = 'committed', resolved_at = 1002, updated_at = 1002, result_version = 1, result_refs = '[]'",
        "closed-by-owner" => "state = 'closed', resolved_at = 1002, updated_at = 1002, outcome_code = 'CLOSED_BY_OWNER'",
        "closed-after-loss" => "state = 'closed', resolved_at = 1002, updated_at = 1002, outcome_code = 'CLOSED_AFTER_PEPPER_LOSS'",
        other => panic!("{other}"),
    };
    conn.execute(&format!("UPDATE creation_operations SET {terminal} WHERE operation_id = ?1"), params![id(n)]).unwrap();
}

fn accepted(conn: &Connection, n: u64, kind: &str) {
    row(conn, n, GENERATION, kind, "accepted");
}

fn settled(path: &Path) -> (DatabaseId, String, Accounting, Population) {
    match examine(path, NOW, &FREE, false).unwrap() {
        Examined::Settled { id, generation, accounting, population, .. } => (id, generation, accounting, population),
        Examined::Pending { .. } => panic!("pending"),
    }
}

/// Every object of the database's directory with its bytes, kind, links and
/// modification time.
fn files(path: &Path) -> Vec<(String, Vec<u8>, u32, u64, i64)> {
    let mut found: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let bytes = if meta.file_type().is_file() { std::fs::read(&path).unwrap_or_default() } else { Vec::new() };
            (path.to_string_lossy().into_owned(), bytes, meta.mode(), meta.nlink(), meta.mtime_nsec() + meta.mtime() * 1_000_000_000)
        })
        .collect();
    found.sort();
    found
}

fn bound<'a>(population: &Population, id: DatabaseId) -> Bound<'a> {
    Bound { identity: identity(), runtime: id, generation: GENERATION, population: population.digest, pending: population.pending, closed: population.closed }
}

fn closing(path: &Path, bound: &Bound<'_>, own_journal: bool) -> (Result<(), ClosureError>, Tally) {
    let mut tally = Tally::default();
    let result = close(path, bound, own_journal, &FREE, || 3000, &mut tally);
    (result, tally)
}

#[test]
fn examination_is_non_mutating_and_accounts_in_the_ledgers_terms() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    let conn = Connection::open(&path).unwrap();
    for n in 1..=4 {
        accepted(&conn, n, CLOSABLE);
    }
    accepted(&conn, 5, "legacy.unregistered.create");
    conn.close().unwrap();
    let before = files(&path);
    let (id, generation, accounting, population) = settled(&path);
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(id, DatabaseId { device: meta.dev(), inode: meta.ino() }, "this invocation's runtime file identity");
    assert_eq!(standing(&path), Standing::Established(identity()), "the logical identity");
    assert_eq!(generation, GENERATION);
    assert_eq!((accounting.accepted_closable, accounting.accepted_preserved, accounting.total, accounting.fingerprinted), (4, 1, 5, 5));
    assert_eq!((population.pending, population.closed), (4, 0));
    assert_eq!(files(&path), before, "nothing created or changed: no -wal, no -shm");
    assert_eq!(settled(&path).3, population, "deterministic");
    verify(&path, id, identity(), GENERATION, &FREE).unwrap();
    assert_eq!(verify(&path, DatabaseId { device: id.device, inode: id.inode + 1 }, identity(), GENERATION, &FREE), Err(Refusal::Changed), "another file within one invocation");
    assert_eq!(verify(&path, id, other(), GENERATION, &FREE), Err(Refusal::Identity), "another logical identity");
    assert!(matches!(verify(&path, id, identity(), EARLIER, &FREE), Err(Refusal::Schema(_))));
    assert_eq!(files(&path), before);
}

#[test]
fn equal_count_populations_with_different_rows_differ() {
    let (first, second) = (Scratch::new(), Scratch::new());
    let (a, b) = (database(&first), database(&second));
    for (path, offset) in [(&a, 0), (&b, 100)] {
        let conn = Connection::open(path).unwrap();
        for n in 1..=3 {
            accepted(&conn, n + offset, DATABASE_MODEL_TYPES[1]);
        }
        conn.close().unwrap();
    }
    let ((_, _, accounting_a, population_a), (id_b, _, accounting_b, population_b)) = (settled(&a), settled(&b));
    assert_eq!(accounting_a, accounting_b, "equal aggregate counts");
    assert_eq!((population_a.pending, population_a.closed), (population_b.pending, population_b.closed));
    assert_ne!(population_a.digest, population_b.digest, "different populations are told apart");
    // Closure bound to one population refuses the other, closing nothing.
    let before = files(&b);
    let (result, _) = closing(&b, &bound(&population_a, id_b), false);
    assert!(matches!(result, Err(ClosureError::Population)), "{result:?}");
    assert_eq!(files(&b), before, "nothing written, the session settled");
    let mut wrong = bound(&population_b, id_b);
    wrong.generation = "00000000000000000000000000000002";
    assert!(matches!(closing(&b, &wrong, false).0, Err(ClosureError::Generation)));
    let mut moved = bound(&population_b, id_b);
    moved.runtime.inode += 1;
    assert!(matches!(closing(&b, &moved, false).0, Err(ClosureError::Database(Refusal::Changed))));
    let mut foreign = bound(&population_b, id_b);
    foreign.identity = other();
    assert!(matches!(closing(&b, &foreign, false).0, Err(ClosureError::Database(Refusal::Identity))));
    assert_eq!(files(&b), before, "refused before any writer opened");
    assert_eq!(settled(&b).3, population_b);
    let (result, tally) = closing(&b, &bound(&population_b, id_b), false);
    result.unwrap();
    assert_eq!(tally, Tally { baseline: 0, attempt: 3, invocation: 3, pages: 1, remaining: 0 });
    let after = settled(&b).3;
    assert_eq!((after.digest, after.pending, after.closed), (population_b.digest, 0, 3), "the digest survives closure");
    let (again, tally) = closing(&b, &bound(&population_b, id_b), false);
    again.unwrap();
    assert_eq!(tally, Tally { baseline: 0, attempt: 3, invocation: 0, pages: 0, remaining: 0 }, "no committed transition is repeated");
}

/// A copy of `path` whose write-ahead log holds frames: the main file is
/// stale (the frames hold the committed change `change`).
fn pending_copy(scratch: &Scratch, path: &Path, change: impl FnOnce(&Connection)) -> PathBuf {
    let copy = scratch.path.join("copy.db");
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    change(&conn);
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    assert!(std::fs::metadata(&wal).unwrap().len() > 0);
    std::fs::copy(path, &copy).unwrap();
    std::fs::copy(&wal, format!("{}-wal", copy.display())).unwrap();
    conn.close().unwrap();
    copy
}

#[test]
fn a_pending_write_ahead_log_is_refused_unread_and_never_settled_by_examination() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    let copy = pending_copy(&scratch, &path, |conn| accepted(conn, 1, DATABASE_MODEL_TYPES[2]));
    let before = files(&copy);
    assert_eq!(examine(&copy, 2_000_000_000_000, &FREE, false), Err(Refusal::Pending));
    let id = match examine(&copy, 2_000_000_000_000, &FREE, true).unwrap() {
        Examined::Pending { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert_eq!(files(&copy), before, "refused and reported without reading the log or settling");
    assert_eq!(verify(&copy, id, identity(), GENERATION, &FREE), Err(Refusal::Pending));
    // Discriminating: an immutable read of the main file alone is stale (it
    // ignores the log's committed row); the contract never relies on it.
    let stale = open_immutable(&copy).unwrap();
    let rows: i64 = stale.query_row("SELECT COUNT(*) FROM creation_operations", [], |row| row.get(0)).unwrap();
    stale.close().unwrap();
    assert_eq!(rows, 0, "the main file alone misses the committed row");
    assert_eq!(settled(&path).2.accepted_closable, 1, "the settled original holds it");
    assert_eq!(files(&copy), before);
}

#[test]
fn unresolved_and_unsupported_journal_objects_are_refused_unchanged() {
    type Prepare = fn(&Path);
    let cases: [(&str, Refusal, Prepare); 9] = [
        ("hot rollback journal", Refusal::RollbackJournal, |path| {
            std::fs::write(format!("{}-journal", path.display()), vec![0xd9u8; 512]).unwrap();
        }),
        ("empty rollback journal", Refusal::RollbackJournal, |path| {
            std::fs::write(format!("{}-journal", path.display()), b"").unwrap();
        }),
        ("rollback journal directory", Refusal::JournalObject("rollback journal"), |path| {
            std::fs::create_dir(format!("{}-journal", path.display())).unwrap();
        }),
        ("write-ahead log symbolic link", Refusal::JournalObject("write-ahead log"), |path| {
            let target = path.with_file_name("elsewhere");
            std::fs::write(&target, vec![1u8; 4096]).unwrap();
            std::os::unix::fs::symlink(&target, format!("{}-wal", path.display())).unwrap();
        }),
        ("write-ahead log directory", Refusal::JournalObject("write-ahead log"), |path| {
            std::fs::create_dir(format!("{}-wal", path.display())).unwrap();
        }),
        ("write-ahead log hard link", Refusal::JournalObject("write-ahead log"), |path| {
            let target = path.with_file_name("linked");
            std::fs::write(&target, b"").unwrap();
            std::fs::hard_link(&target, format!("{}-wal", path.display())).unwrap();
        }),
        ("shared memory directory", Refusal::JournalObject("shared memory"), |path| {
            std::fs::create_dir(format!("{}-shm", path.display())).unwrap();
        }),
        ("database hard link (alias)", Refusal::Object, |path| {
            std::fs::hard_link(path, path.with_file_name("alias.db")).unwrap();
        }),
        ("unsupported header (not WAL)", Refusal::NotApplication, |path| {
            let conn = Connection::open(path).unwrap();
            let _: String = conn.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0)).unwrap();
            conn.close().unwrap();
        }),
    ];
    for (name, refusal, prepare) in cases {
        let scratch = Scratch::new();
        let path = database(&scratch);
        let conn = Connection::open(&path).unwrap();
        accepted(&conn, 1, CLOSABLE);
        conn.close().unwrap();
        let (id, _, _, population) = settled(&path);
        prepare(&path);
        let before = files(&path);
        assert_eq!(examine(&path, 0, &FREE, true), Err(refusal.clone()), "{name}");
        let (result, _) = closing(&path, &bound(&population, id), true);
        match result {
            Err(ClosureError::Database(found)) => assert_eq!(found, refusal, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert_eq!(files(&path), before, "{name}: preserved byte for byte, nothing created");
    }
}

#[test]
fn ineligible_databases_holders_and_identity_changes_are_refused_by_class() {
    let scratch = Scratch::new();
    assert_eq!(examine(&scratch.path.join("absent.db"), 0, &FREE, false), Err(Refusal::Missing));
    std::fs::create_dir(scratch.path.join("directory.db")).unwrap();
    assert_eq!(examine(&scratch.path.join("directory.db"), 0, &FREE, false), Err(Refusal::Object));
    std::fs::write(scratch.path.join("text.db"), vec![b'x'; 200]).unwrap();
    assert_eq!(examine(&scratch.path.join("text.db"), 0, &FREE, false), Err(Refusal::NotApplication));
    std::fs::write(scratch.path.join("short.db"), b"SQLite format 3\0").unwrap();
    assert_eq!(examine(&scratch.path.join("short.db"), 0, &FREE, false), Err(Refusal::NotApplication));
    let path = database(&scratch);
    std::os::unix::fs::symlink(&path, scratch.path.join("link.db")).unwrap();
    assert_eq!(examine(&scratch.path.join("link.db"), 0, &FREE, false), Err(Refusal::Object));
    let long = PathBuf::from(format!("/{}", "a".repeat(PATH_LIMIT)));
    assert!(matches!(examine(&long, 0, &FREE, false), Err(Refusal::Unavailable(_))));
    let before = files(&path);
    let held = Probe { holder: Some("another process (4242) holds the application Database"), extra: 0 };
    assert!(matches!(examine(&path, 0, &held, false), Err(Refusal::Holder(_))));
    // A second descriptor of the examined object: the connection's is not
    // established as the only one, so continuity is refused.
    let aliased = Probe { holder: None, extra: 1 };
    assert_eq!(examine(&path, 0, &aliased, false), Err(Refusal::Changed));
    assert_eq!(files(&path), before);
    // Temporary access failure.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(matches!(examine(&path, 0, &FREE, false), Err(Refusal::Unavailable(_))));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE note_deletion_snapshots").unwrap();
    conn.close().unwrap();
    assert!(matches!(examine(&path, 0, &FREE, false), Err(Refusal::Schema(_))));
    // A database substituted at the same path within one invocation is
    // another file: refused by runtime continuity, whatever it holds.
    let fresh = Scratch::new();
    let (id, _, _, population) = settled(&database(&fresh));
    let elsewhere = Scratch::new();
    let substitute = database(&elsewhere);
    std::fs::rename(&substitute, fresh.path.join("app.db")).unwrap();
    let (result, _) = closing(&fresh.path.join("app.db"), &bound(&population, id), false);
    assert!(matches!(result, Err(ClosureError::Database(Refusal::Changed))), "{result:?}");
    assert!(matches!(verify(&fresh.path.join("app.db"), id, identity(), GENERATION, &FREE), Err(Refusal::Changed)));
}

/// A ledger of `eligible` closable rows interspersed one to one with
/// current-generation committed rows, earlier-generation accepted rows and
/// rows another authority closed, plus `prior` rows a previous replacement
/// closed.
fn interspersed(path: &Path, eligible: u64, prior: u64) {
    let mut conn = Connection::open(path).unwrap();
    let tx = conn.transaction().unwrap();
    let mut n = 0;
    for index in 0..eligible {
        n += 1;
        row(&tx, n, GENERATION, CLOSABLE, "accepted");
        n += 1;
        match index % 3 {
            0 => row(&tx, n, GENERATION, CLOSABLE, "committed"),
            1 => row(&tx, n, EARLIER, CLOSABLE, "accepted"),
            _ => row(&tx, n, GENERATION, CLOSABLE, "closed-by-owner"),
        }
    }
    for _ in 0..prior {
        n += 1;
        row(&tx, n, GENERATION, CLOSABLE, "closed-after-loss");
    }
    tx.commit().unwrap();
    conn.close().unwrap();
}

fn states(path: &Path) -> Vec<(String, String, String, Option<String>)> {
    let conn = Connection::open(path).unwrap();
    let rows = conn
        .prepare("SELECT operation_id, generation, state, outcome_code FROM creation_operations ORDER BY operation_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    conn.close().unwrap();
    rows
}

/// B3: more than 1,000 eligible rows interspersed with terminal and
/// earlier-generation rows and prior closures close in cursor-bounded pages
/// with exactly two complete traversals per sweep; each page's selection
/// visits only its own key range (its virtual-machine steps do not grow
/// with the rows closed before it), and both statements use the primary
/// key's index as a range.
#[test]
fn the_closure_sweep_is_linear_and_exact() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    let eligible = 2 * CLOSURE_PAGE as u64 + 250;
    interspersed(&path, eligible, 7);
    let before = states(&path);
    let (id, _, accounting, population) = settled(&path);
    assert_eq!((population.pending, population.closed, accounting.closed_after_loss), (eligible, 7, 7));
    observe::reset();
    let (result, tally) = closing(&path, &bound(&population, id), false);
    result.unwrap();
    let (traversals, steps) = observe::taken();
    assert_eq!(tally, Tally { baseline: 7, attempt: eligible, invocation: eligible, pages: 3, remaining: 0 });
    assert_eq!(traversals, 2, "one complete verification before the sweep and one after, never per page");
    assert_eq!(steps.len(), 4, "three closing pages and the empty one that ends the sweep: {steps:?}");
    assert!(steps[2] < steps[0], "the last partial page visits only its own range: {steps:?}");
    assert!(steps[1] <= steps[0] + steps[0] / 10, "a later full page costs what the first did: {steps:?}");
    assert!(steps[3] < steps[0] / 10, "the final empty selection starts after the cursor: {steps:?}");
    let after = states(&path);
    let mut changed = 0;
    for (old, new) in before.iter().zip(&after) {
        assert_eq!((&old.0, &old.1), (&new.0, &new.1));
        if old != new {
            changed += 1;
            assert_eq!((old.1.as_str(), old.2.as_str(), new.2.as_str()), (GENERATION, "accepted", "closed"));
            assert_eq!(new.3.as_deref(), Some(CLOSED_AFTER_PEPPER_LOSS));
        }
    }
    assert_eq!(changed, eligible, "exactly the population; earlier-generation and terminal rows untouched");
    let settled_after = settled(&path).3;
    assert_eq!((settled_after.digest, settled_after.pending, settled_after.closed), (population.digest, 0, eligible + 7));

    // The plans: both page statements are range searches of the primary
    // key's index, never a scan from the beginning.
    let conn = Connection::open(&path).unwrap();
    let types = types_sql();
    for statement in [
        format!(
            "SELECT COUNT(*), MAX(operation_id) FROM (SELECT operation_id FROM creation_operations INDEXED BY sqlite_autoindex_creation_operations_1
             WHERE operation_id > ?1 AND generation = ?2 AND state = 'accepted' AND operation_type IN {types} ORDER BY operation_id LIMIT ?3)"
        ),
        format!(
            "UPDATE creation_operations INDEXED BY sqlite_autoindex_creation_operations_1 SET state = 'closed'
             WHERE operation_id > ?1 AND operation_id <= ?2 AND generation = ?3 AND state = 'accepted' AND operation_type IN {types}"
        ),
    ] {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {statement}"))
            .unwrap()
            .query_map(params!["", "", GENERATION], |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let joined = plan.join(" | ");
        println!("WP7C-C1-PLAN {joined}");
        assert!(joined.contains("USING INDEX sqlite_autoindex_creation_operations_1 (operation_id>?"), "{joined}");
    }
    conn.close().unwrap();
    println!("WP7C-C1-SWEEP eligible {eligible} interspersed {} prior 7: traversals {traversals}, page selection steps {steps:?}", before.len() as u64 - eligible - 7);
}

#[test]
fn empty_and_single_page_populations_close_exactly() {
    for eligible in [0u64, 1, CLOSURE_PAGE as u64] {
        let scratch = Scratch::new();
        let path = database(&scratch);
        interspersed(&path, eligible, 0);
        let (id, _, _, population) = settled(&path);
        observe::reset();
        let (result, tally) = closing(&path, &bound(&population, id), false);
        result.unwrap();
        assert_eq!(observe::taken().0, 2);
        assert_eq!(tally, Tally { baseline: 0, attempt: eligible, invocation: eligible, pages: u64::from(eligible > 0), remaining: 0 }, "{eligible}");
    }
}

/// N1, B3: an interrupted sweep and an uncertain page commit reconcile from
/// the authoritative rows; the cursor never advances over an uncertain
/// page; committed transitions are never repeated; the current attempt's
/// progress is told apart from earlier replacements' closures.
#[test]
fn interrupted_and_uncertain_pages_reconcile_without_repetition() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    let eligible = 2 * CLOSURE_PAGE as u64 + 3;
    interspersed(&path, eligible, 4);
    let (id, _, _, population) = settled(&path);
    let bound = bound(&population, id);
    stop::arm(1);
    let (result, tally) = closing(&path, &bound, false);
    assert!(matches!(result, Err(ClosureError::Stopped)));
    assert_eq!(tally, Tally { baseline: 4, attempt: CLOSURE_PAGE as u64, invocation: CLOSURE_PAGE as u64, pages: 1, remaining: eligible - CLOSURE_PAGE as u64 });
    assert!(!PathBuf::from(format!("{}-wal", path.display())).exists(), "the session closed checked and settled");
    let first = states(&path);
    stop::uncertain_after(0);
    let (result, tally) = closing(&path, &bound, false);
    assert!(matches!(result, Err(ClosureError::Uncertain(_))), "{result:?}");
    assert_eq!((tally.attempt, tally.invocation, tally.pages), (CLOSURE_PAGE as u64, 0, 0), "an uncertain page is not counted");
    let second = states(&path);
    let closed = |rows: &[(String, String, String, Option<String>)]| rows.iter().filter(|row| row.3.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).count() as u64;
    assert_eq!(closed(&second), 4 + 2 * CLOSURE_PAGE as u64, "the uncertain page did commit: the rows decide");
    for row in first.iter().filter(|row| row.3.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)) {
        assert!(second.contains(row), "never repeated");
    }
    observe::reset();
    let (result, tally) = closing(&path, &bound, false);
    result.unwrap();
    assert_eq!(observe::taken().0, 2, "a resumption verifies completely again, then sweeps once");
    assert_eq!(tally, Tally { baseline: 4, attempt: eligible, invocation: 3, pages: 1, remaining: 0 });
    assert_eq!(closed(&states(&path)), 4 + eligible);
}

/// B2: the attempt's own interrupted closure left committed pages in a
/// pending log; only the authorized session settles it (through the Store),
/// verifies and completes; without that authority it is refused unchanged.
/// A closure whose log the checked closure could not settle is not
/// verified.
#[test]
fn the_attempts_own_pending_log_is_settled_only_with_authority() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    interspersed(&path, 5, 0);
    let (_, _, _, population) = settled(&path);
    let copy = pending_copy(&scratch, &path, |conn| {
        conn.execute(
            "UPDATE creation_operations SET state = 'closed', resolved_at = 2000, updated_at = 2000, outcome_code = ?1
             WHERE operation_id IN (?2, ?3)",
            params![CLOSED_AFTER_PEPPER_LOSS, id(1), id(3)],
        )
        .unwrap();
    });
    let id = match examine(&copy, 0, &FREE, true).unwrap() {
        Examined::Pending { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let limits = bound(&population, id);
    let before = files(&copy);
    assert!(matches!(closing(&copy, &limits, false).0, Err(ClosureError::Database(Refusal::Pending))));
    assert_eq!(files(&copy), before, "refused without settlement");
    let (result, tally) = closing(&copy, &limits, true);
    result.unwrap();
    assert_eq!(tally, Tally { baseline: 0, attempt: 5, invocation: 3, pages: 1, remaining: 0 }, "the log's two committed closures reconciled");
    let (_, _, _, after) = settled(&copy);
    assert_eq!((after.digest, after.pending, after.closed), (population.digest, 0, 5));

    // Post-closure verification with an unresolved log.
    let scratch = Scratch::new();
    let path = database(&scratch);
    interspersed(&path, 2, 0);
    let (id, _, _, population) = settled(&path);
    stop::retain_reader();
    let (result, _) = closing(&path, &bound(&population, id), false);
    assert!(matches!(result, Err(ClosureError::Unsettled(Refusal::Pending))), "{result:?}");
    // Once settled, the same bound closure verifies with nothing to close.
    let (result, tally) = closing(&path, &bound(&population, id), false);
    result.unwrap();
    assert_eq!((tally.attempt, tally.invocation), (2, 0));
}

/// N2: every formatted statement stays within its working term, and the
/// measured Rust heap of an examination at a long configured path stays
/// within the connection allowance and the authoritative access's term.
#[test]
fn the_working_terms_bound_every_formatted_statement() {
    let types = types_sql();
    assert!((types.len() as u64) < SQL_BYTES / 2, "{}", types.len());
    let scratch = Scratch::new();
    let mut directory = scratch.path.clone();
    while directory.as_os_str().len() < 400 {
        directory.push("d".repeat(60));
    }
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("app.db");
    std::fs::copy(database(&scratch), &path).unwrap();
    interspersed(&path, 3, 0);
    let (examined, measured) = crate::allocations::measure_charged(|| examine(&path, 0, &FREE, false));
    assert!(matches!(examined, Ok(Examined::Settled { .. })));
    let reserved = crate::authentication::allocation::CONNECTION_BYTES + WORKING_BYTES;
    assert!(measured <= reserved, "measured {measured} > reserved {reserved}");
    println!("WP7C-C1-WORKING path {} bytes: examination measured {measured} of {reserved} (working term {WORKING_BYTES})", path.as_os_str().len());
}

fn log_of(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", path.display()))
}

fn shm_of(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}-shm", path.display()))
}

/// The application tables and rows of `path` with the logical identity's
/// one metadata entry taken out, and that entry.
fn without_identity(path: &Path) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let mut dump = contents(path);
    let mut entries = Vec::new();
    for (table, rows) in &mut dump {
        if table == "app_meta" {
            entries = rows.iter().filter(|row| row.starts_with(&format!("{}|", identity::IDENTITY_KEY))).cloned().collect();
            rows.retain(|row| !row.starts_with(&format!("{}|", identity::IDENTITY_KEY)));
        }
    }
    (dump, entries)
}

/// C2 (D11.1, D11.3). Examination of an unidentified database changes
/// nothing and reports enrollment as required; enrollment writes exactly
/// the one reserved metadata entry (every other table and row, the creation
/// generation and the population unchanged), settles, and is verified by an
/// authoritative reopening of the same file; an established identity is
/// never replaced, a malformed one refuses, and a database that changed
/// since its confirmation is not enrolled.
#[test]
fn enrollment_writes_exactly_one_identity_and_preserves_everything_else() {
    let scratch = Scratch::new();
    let path = unidentified(&scratch);
    interspersed(&path, 3, 2);
    let before = files(&path);
    let (rows_before, entries_before) = without_identity(&path);
    assert!(entries_before.is_empty());
    let examined = examine(&path, NOW, &FREE, false).unwrap();
    assert_eq!(examined.identity(), Standing::Absent, "enrollment required");
    assert_eq!(files(&path), before, "examination wrote nothing");
    let proposed = DatabaseIdentity::generate().unwrap();
    let reopened = enroll(&path, &examined, proposed, &FREE, NOW).unwrap();
    assert_eq!(reopened.identity(), Standing::Established(proposed));
    assert!(same_standing(&examined, &reopened) && reopened.id() == examined.id(), "the same file, generation, population and accounting");
    let (rows_after, entries_after) = without_identity(&path);
    assert_eq!(rows_after, rows_before, "nothing but the identity's entry changed");
    assert_eq!(entries_after, vec![format!("{}|{}", identity::IDENTITY_KEY, proposed.hex().as_str())]);
    assert!(!log_of(&path).exists() && !shm_of(&path).exists(), "checked closure settled the log");
    assert_eq!(settled(&path).1, GENERATION, "the creation generation is not rotated");

    // Never replaced: an established identity, whether the confirmation
    // knew it or is stale.
    let again = examine(&path, NOW, &FREE, false).unwrap();
    assert!(matches!(enroll(&path, &again, other(), &FREE, NOW), Err(EnrollmentFailure { error: EnrollmentError::Contradicted, written: Written::Nothing })));
    let failure = enroll(&path, &examined, other(), &FREE, NOW).unwrap_err();
    assert!(matches!(failure, EnrollmentFailure { error: EnrollmentError::Database(Refusal::Changed), written: Written::Nothing }), "{failure:?}");
    assert_eq!(standing(&path), Standing::Established(proposed), "preserved");

    // A malformed identity is never treated as absent.
    let conn = Connection::open(&path).unwrap();
    conn.execute("UPDATE app_meta SET value = 'not-an-identity' WHERE key = ?1", [identity::IDENTITY_KEY]).unwrap();
    conn.close().unwrap();
    let malformed = files(&path);
    assert_eq!(examine(&path, NOW, &FREE, false), Err(Refusal::InvalidIdentity));
    let failure = enroll(&path, &examined, other(), &FREE, NOW).unwrap_err();
    assert!(matches!(failure, EnrollmentFailure { error: EnrollmentError::Database(Refusal::Changed), written: Written::Nothing }), "{failure:?}");
    assert_eq!(files(&path), malformed, "nothing written over it");

    // Changed since its confirmation: the population, the generation, or
    // the file itself.
    let changes: [(&str, fn(&Path)); 3] = [
        ("population", |path| {
            let conn = Connection::open(path).unwrap();
            accepted(&conn, 9_999, CLOSABLE);
            conn.close().unwrap();
        }),
        ("generation", |path| {
            let conn = Connection::open(path).unwrap();
            conn.execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", ["2".repeat(32)]).unwrap();
            conn.close().unwrap();
        }),
        ("file", |path| {
            let copy = path.with_file_name("moved.db");
            std::fs::copy(path, &copy).unwrap();
            std::fs::rename(&copy, path).unwrap();
        }),
    ];
    for (change, apply) in changes {
        let scratch = Scratch::new();
        let path = unidentified(&scratch);
        interspersed(&path, 2, 0);
        let examined = examine(&path, NOW, &FREE, false).unwrap();
        apply(&path);
        let failure = enroll(&path, &examined, DatabaseIdentity::generate().unwrap(), &FREE, NOW).unwrap_err();
        let expected = match change {
            "population" => matches!(failure.error, EnrollmentError::Population),
            "generation" => matches!(failure.error, EnrollmentError::Generation),
            _ => matches!(failure.error, EnrollmentError::Database(Refusal::Changed)),
        };
        assert!(expected && failure.written == Written::Nothing, "{change}: {failure:?}");
        let conn = Connection::open(&path).unwrap();
        assert!(identity::read(&conn).unwrap() == Ok(Standing::Absent), "{change}: nothing enrolled");
        conn.close().unwrap();
    }
}

/// C2 (D11.3, uncertain outcomes). A lost commit confirmation is reconciled
/// by the authoritative reopening as exactly the proposed identity; a
/// rolled-back transaction reported uncertain is established as not
/// committed; an outcome the reopening cannot establish stays uncertain,
/// and the next examination reports whatever was committed, so a later
/// attempt reuses it rather than writing another identity.
#[test]
fn uncertain_enrollment_is_reconciled_for_exactly_the_proposed_identity() {
    use enrollment_fault::Fault;
    for fault in [Fault::Lost, Fault::RolledBack, Fault::Unresolved] {
        let scratch = Scratch::new();
        let path = unidentified(&scratch);
        interspersed(&path, 2, 0);
        let examined = examine(&path, NOW, &FREE, false).unwrap();
        let proposed = DatabaseIdentity::generate().unwrap();
        enrollment_fault::arm(fault);
        let outcome = enroll(&path, &examined, proposed, &FREE, NOW);
        let after = standing(&path);
        match fault {
            Fault::Lost => {
                assert_eq!(outcome.map(|reopened| reopened.identity()).ok(), Some(Standing::Established(proposed)), "reconciled as committed");
            }
            Fault::RolledBack => {
                let failure = outcome.unwrap_err();
                assert!(matches!(failure, EnrollmentFailure { error: EnrollmentError::Failed(_), written: Written::Nothing }), "{failure:?}");
                assert_eq!(after, Standing::Absent, "established as not committed");
            }
            Fault::Unresolved => {
                let failure = outcome.unwrap_err();
                assert!(matches!(failure, EnrollmentFailure { error: EnrollmentError::Uncertain(_), written: Written::Unknown }), "{failure:?}");
                assert_eq!(after, Standing::Established(proposed), "the next examination finds what was committed");
                let renewed = examine(&path, NOW, &FREE, false).unwrap();
                assert!(enroll(&path, &renewed, other(), &FREE, NOW).is_err(), "never a second identity");
                assert_eq!(standing(&path), Standing::Established(proposed));
            }
        }
        assert!(!log_of(&path).exists(), "{fault:?}: settled");
    }
}

/// C2 (S07, D11.2, D11.4). The binding is the logical identity: after the
/// database's file moved to another inode between invocations (a copy
/// renamed over it), a new invocation establishes its own runtime identity
/// and closes the bound population; a database with another logical
/// identity (even of the same generation, counts and population), without
/// one, or with a malformed one is refused before any writer opens.
#[test]
fn the_logical_identity_survives_a_changed_file_and_refuses_substitution() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    interspersed(&path, 4, 0);
    let (id, _, _, population) = settled(&path);
    let copy = scratch.path.join("moved.db");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::rename(&copy, &path).unwrap();
    let (renewed, _, _, unchanged) = settled(&path);
    assert_ne!(renewed, id, "another runtime file identity");
    assert_eq!(unchanged, population);
    let (result, _) = closing(&path, &bound(&population, id), false);
    assert!(matches!(result, Err(ClosureError::Database(Refusal::Changed))), "an earlier invocation's runtime identity is never reused: {result:?}");
    let (result, tally) = closing(&path, &bound(&population, renewed), false);
    result.unwrap();
    assert_eq!((tally.attempt, tally.invocation), (4, 4));
    println!("WP7C-C2-INODE runtime {}:{} -> {}:{}; logical {IDENTITY} kept; closed {}", id.device, id.inode, renewed.device, renewed.inode, tally.invocation);

    type Prepare = fn(&Path);
    let cases: [(&str, Refusal, Prepare); 3] = [
        ("another logical identity", Refusal::Identity, |path| enroll_as(path, other())),
        ("no logical identity", Refusal::Identity, |_| {}),
        ("malformed logical identity", Refusal::InvalidIdentity, |path| {
            let conn = Connection::open(path).unwrap();
            conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", [identity::IDENTITY_KEY, &IDENTITY.to_uppercase()]).unwrap();
            conn.close().unwrap();
        }),
    ];
    for (name, refusal, prepare) in cases {
        let scratch = Scratch::new();
        let path = unidentified(&scratch);
        interspersed(&path, 4, 0);
        prepare(&path);
        let (substitute, generation, _, equal) = match examine(&path, NOW, &FREE, false) {
            Ok(Examined::Settled { id, generation, accounting, population, .. }) => (id, generation, accounting, population),
            Err(found) => {
                assert_eq!(found, refusal, "{name}: examination");
                let conn = Connection::open(&path).unwrap();
                let generation: String = conn.query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0)).unwrap();
                conn.close().unwrap();
                let meta = std::fs::metadata(&path).unwrap();
                (DatabaseId { device: meta.dev(), inode: meta.ino() }, generation, Accounting::default(), population)
            }
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!((generation.as_str(), equal), (GENERATION, population), "{name}: equal generation, counts and population");
        let before = files(&path);
        let (result, tally) = closing(&path, &bound(&population, substitute), false);
        match result {
            Err(ClosureError::Database(found)) => assert_eq!(found, refusal, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert_eq!(tally.invocation, 0);
        assert_eq!(verify(&path, substitute, identity(), GENERATION, &FREE), Err(refusal.clone()), "{name}");
        assert_eq!(files(&path), before, "{name}: refused before any writer opened, nothing created");
    }
}

/// C2 (D11.5). A pending log: the committed logical identity is established
/// before any writable access, first by the main file's own identity, then
/// against the log-inclusive state read only; the writer confirms it again
/// with the generation and population before settling. The attempt's own
/// log on a database whose file identity differs from the earlier
/// invocation's is settled; a log that commits another identity or
/// generation, and a foreign main file, are refused with the main file and
/// the log unchanged, the foreign main file before SQLite reads its log.
#[test]
fn a_pending_log_is_settled_only_for_the_established_logical_identity() {
    let scratch = Scratch::new();
    let path = database(&scratch);
    interspersed(&path, 5, 0);
    let (original, _, _, population) = settled(&path);
    let own = pending_copy(&scratch, &path, |conn| {
        conn.execute(
            "UPDATE creation_operations SET state = 'closed', resolved_at = 2000, updated_at = 2000, outcome_code = ?1 WHERE operation_id IN (?2, ?3)",
            params![CLOSED_AFTER_PEPPER_LOSS, id(1), id(3)],
        )
        .unwrap();
    });
    let examined = examine(&own, NOW, &FREE, true).unwrap();
    assert_eq!(examined, Examined::Pending { id: examined.id(), main: Standing::Established(identity()) });
    assert_ne!(examined.id(), original, "another file than the earlier invocation's");
    let (result, tally) = closing(&own, &bound(&population, examined.id()), true);
    result.unwrap();
    assert_eq!((tally.attempt, tally.invocation), (5, 3), "the log's committed closures reconciled");
    assert!(!log_of(&own).exists(), "settled");

    type Change = fn(&Connection);
    let cases: [(&str, Change); 2] = [
        ("another identity in the log", |conn| {
            conn.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", [OTHER, identity::IDENTITY_KEY]).unwrap();
        }),
        ("another generation in the log", |conn| {
            conn.execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", ["3".repeat(32)]).unwrap();
        }),
    ];
    for (name, change) in cases {
        let scratch = Scratch::new();
        let path = database(&scratch);
        interspersed(&path, 2, 0);
        let (_, _, _, population) = settled(&path);
        let copy = pending_copy(&scratch, &path, change);
        let examined = examine(&copy, NOW, &FREE, true).unwrap();
        assert_eq!(examined.identity(), Standing::Established(identity()), "{name}: the main file alone shows the bound identity");
        let (main, log) = (std::fs::read(&copy).unwrap(), std::fs::read(log_of(&copy)).unwrap());
        let (result, _) = closing(&copy, &bound(&population, examined.id()), true);
        let refused = match name {
            "another identity in the log" => matches!(result, Err(ClosureError::Database(Refusal::Identity))),
            _ => matches!(result, Err(ClosureError::Generation)),
        };
        assert!(refused, "{name}: {result:?}");
        assert_eq!((std::fs::read(&copy).unwrap(), std::fs::read(log_of(&copy)).unwrap()), (main, log), "{name}: main file and log unchanged, nothing checkpointed");
    }

    // A foreign main file (another logical identity) with a log: refused by
    // its own identity before SQLite opens it to read the log.
    let scratch = Scratch::new();
    let path = unidentified(&scratch);
    interspersed(&path, 2, 0);
    enroll_as(&path, other());
    let (_, _, _, population) = settled(&path);
    let copy = pending_copy(&scratch, &path, |conn| accepted(conn, 7_000, CLOSABLE));
    let examined = examine(&copy, NOW, &FREE, true).unwrap();
    let before = files(&copy);
    assert!(!shm_of(&copy).exists());
    let (result, _) = closing(&copy, &bound(&population, examined.id()), true);
    assert!(matches!(result, Err(ClosureError::Database(Refusal::Identity))), "{result:?}");
    assert_eq!(files(&copy), before, "no shared memory created: the log was never read");
}
