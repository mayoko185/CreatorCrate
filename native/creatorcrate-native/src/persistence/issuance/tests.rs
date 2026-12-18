//! Original, exclusive and recovery issuance transactions against a real
//! SQLite database with the application's own schema (every
//! `migrations/*.sql`) and the native records.

use std::path::PathBuf;

use rusqlite::{Connection, params};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::Store;
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER_OWNER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const OLD_GENERATION: &str = "00000000000000000000000000000001";
const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Project 7 with category 40, Book 3 with Chapter 5, Release 9.
struct Db {
    _scratch: Scratch,
    path: PathBuf,
    store: Store,
}

impl Db {
    fn new() -> Db {
        let scratch = Scratch::new();
        let path = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images');
                 INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (40, 7, 'Final', 'final', 0, 1);
                 INSERT INTO books (id, title, sort_order) VALUES (3, 'b', 0);
                 INSERT INTO chapters (id, book_id, title, sort_order) VALUES (5, 3, 'c', 0);
                 INSERT INTO releases (id, project_id, title) VALUES (9, 7, 'r');",
            )
            .unwrap();
        let store = Store::open(&path).unwrap();
        Db { _scratch: scratch, path, store }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn write<T>(&mut self, body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>) -> T {
        self.store.write(body).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn row(&self, id: &str, owner: &str, kind: &str, scope: &str, generation: &str, state: &str, deadline_offset: i64) {
        let now = super::super::now_ms();
        let conn = self.conn();
        // Every operation starts issued and moves only by legal transitions.
        conn.execute(
            "INSERT INTO creation_operations
                 (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'issued', ?6, ?7, ?6)",
            params![id, generation, owner, kind, scope, now - 1000, now + deadline_offset],
        )
        .unwrap();
        let step = |sql: &str| conn.execute(sql, [id]).unwrap();
        if matches!(state, "accepted" | "committed" | "rejected") {
            step(&format!(
                "UPDATE creation_operations SET state = 'accepted', fingerprint_version = 1, payload_fingerprint = '{FP}',
                     accepted_at = issued_at, updated_at = issued_at WHERE operation_id = ?1"
            ));
        }
        match state {
            "committed" => step(
                "UPDATE creation_operations SET state = 'committed', resolved_at = issued_at, updated_at = issued_at,
                     result_version = 1, result_refs = '[]' WHERE operation_id = ?1",
            ),
            "rejected" | "closed" => step(&format!(
                "UPDATE creation_operations SET state = '{state}', resolved_at = issued_at, updated_at = issued_at,
                     outcome_code = 'CLOSED_BY_OWNER' WHERE operation_id = ?1"
            )),
            _ => 0,
        };
    }

    fn state(&self, id: &str) -> (String, i64, Option<String>) {
        self.conn()
            .query_row(
                "SELECT state, admission_deadline, payload_fingerprint FROM creation_operations WHERE operation_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }
}

fn op(n: u8) -> String {
    format!("{n:02x}").repeat(16)
}

fn issuance(id: &str, owner: &str, kind: &str, scope: &str, exclusive: bool) -> Issuance {
    let registered = registered(kind).unwrap();
    let issued_at = super::super::now_ms();
    Issuance {
        registered,
        operation_id: id.to_owned(),
        owner_key: owner.to_owned(),
        target_scope: scope.to_owned(),
        issued_at,
        admission_deadline: issued_at + ADMISSION_WINDOW_MS,
        exclusive: exclusive || registered.policy() == Policy::Exclusive,
    }
}

fn recovery(id: &str, owner: &str, kind: &str, scope: &str) -> Recovery {
    Recovery { registered: registered(kind).unwrap(), operation_id: id.to_owned(), owner_key: owner.to_owned(), target_scope: scope.to_owned() }
}

#[test]
fn every_registered_type_keeps_its_scope_grammar() {
    let cases: [(&str, &[&str], &[&str]); 16] = [
        ("notes.book.create", &["books"], &["book", "books:1"]),
        ("notes.chapter.create", &["book:3"], &["book:03", "book:0", "chapter:3", "book:9007199254740992"]),
        ("notes.page.create", &["book:3", "chapter:5"], &["project:7", "book:", "chapter:-1"]),
        ("notes.project-note.create", &["project:7"], &["project:7:x", "project:+7"]),
        ("processing.preset.create", &["processing-presets:convert", "processing-presets:watermark"], &["processing-presets:other"]),
        ("processing.preset.import", &["processing-presets:workflow-prompt"], &["processing-presets:"]),
        ("projects.asset-category.disabled.create", &["project:7:asset-categories"], &["project:7"]),
        ("settings.project-option.create", &["project-options:status", "project-options:project-type"], &["project-options:x"]),
        ("releases.release.create", &["releases"], &["release"]),
        ("releases.selected-assets-release.create", &["project:9007199254740991"], &["project:9007199254740992"]),
        ("releases.category-release.create", &["project:7:category:40"], &["project:7:category:0"]),
        ("releases.signature.create", &["release-signatures"], &["signatures"]),
        ("settings.tag.create", &["tags"], &["tag"]),
        ("settings.asset-category-default.create", &["asset-category-defaults"], &["defaults"]),
        ("releases.social-prep.activate", &["releases/9/social-prep"], &["releases/9/social"]),
        ("releases.social-prep.reissue", &["releases/9/social-prep"], &["releases/09/social-prep"]),
    ];
    for (kind, valid, invalid) in cases {
        let registered = registered(kind).unwrap_or_else(|| panic!("{kind} is registered"));
        for scope in valid {
            assert!(registered.accepts(scope), "{kind} accepts {scope}");
        }
        for scope in invalid {
            assert!(!registered.accepts(scope), "{kind} refuses {scope}");
        }
    }
    assert!(registered("notes.unknown.create").is_none());
    assert_eq!(registered("notes.page.create").unwrap().policy(), Policy::Exclusive);
    assert_eq!(REGISTERED.iter().filter(|r| r.policy == Policy::Exclusive).count(), 1);
}

#[test]
fn original_issuance_inserts_one_issued_row_in_the_current_generation() {
    let mut db = Db::new();
    let request = issuance(&op(1), OWNER, "notes.chapter.create", "book:3", false);
    let Issued::Committed(committed) = db.write(|w| w.issue_creation_operation(&request)) else { panic!("issued") };
    assert_eq!(committed.generation(), GENERATION);
    assert_eq!(committed.operation_id(), op(1));
    assert_eq!(committed.admission_deadline(), request.admission_deadline);
    assert!(!committed.reconciled());
    let (state, deadline, fingerprint) = db.state(&op(1));
    assert_eq!((state.as_str(), deadline, fingerprint), ("issued", request.admission_deadline, None));
    let (owner, kind, scope, issued_at, generation): (String, String, String, i64, String) = db
        .conn()
        .query_row(
            "SELECT owner_key, operation_type, target_scope, issued_at, generation FROM creation_operations WHERE operation_id = ?1",
            [op(1)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .unwrap();
    assert_eq!((owner.as_str(), kind.as_str(), scope.as_str(), issued_at, generation.as_str()),
        (OWNER, "notes.chapter.create", "book:3", request.issued_at, GENERATION));
}

#[test]
fn issuance_needs_the_scope_parent_now() {
    let mut db = Db::new();
    let cases = [
        ("notes.chapter.create", "book:4"),
        ("notes.page.create", "chapter:6"),
        ("notes.project-note.create", "project:8"),
        ("projects.asset-category.disabled.create", "project:8:asset-categories"),
        ("releases.selected-assets-release.create", "project:8"),
        ("releases.category-release.create", "project:7:category:41"),
        ("releases.social-prep.activate", "releases/10/social-prep"),
    ];
    for (n, (kind, scope)) in cases.iter().enumerate() {
        let request = issuance(&op(10 + n as u8), OWNER, kind, scope, false);
        assert!(matches!(db.write(|w| w.issue_creation_operation(&request)), Issued::ScopeNotFound), "{kind} {scope}");
    }
    assert_eq!(db.count("SELECT COUNT(*) FROM creation_operations"), 0);
}

#[test]
fn an_uncertain_insert_is_reconciled_by_exact_identity_never_repeated() {
    let mut db = Db::new();
    let request = issuance(&op(2), OWNER, "settings.tag.create", "tags", false);
    let Issued::Committed(first) = db.write(|w| w.issue_creation_operation(&request)) else { panic!() };
    // The same attempt again (a lost confirmation): its own row, not another.
    let Issued::Committed(again) = db.write(|w| w.issue_creation_operation(&request)) else { panic!() };
    assert!(again.reconciled());
    assert_eq!((again.operation_id(), again.admission_deadline(), again.generation()),
        (first.operation_id(), first.admission_deadline(), first.generation()));
    assert_eq!(db.count("SELECT COUNT(*) FROM creation_operations"), 1);
    // Another identity under the same id is a conflict, never adopted.
    let mut other = issuance(&op(2), OTHER_OWNER, "settings.tag.create", "tags", false);
    other.issued_at = request.issued_at;
    other.admission_deadline = request.admission_deadline;
    assert!(db.store.write(|w| w.issue_creation_operation(&other)).is_err());
    assert_eq!(db.count("SELECT COUNT(*) FROM creation_operations"), 1);
}

#[test]
fn exclusive_issuance_is_fenced_by_unresolved_operations_in_one_transaction() {
    let mut db = Db::new();
    // Expired unused, terminal and earlier-generation rows do not fence.
    db.row(&op(20), OWNER, "notes.page.create", "book:3", GENERATION, "issued", -1);
    db.row(&op(21), OWNER, "notes.page.create", "book:3", GENERATION, "committed", 1000);
    db.row(&op(22), OWNER, "notes.page.create", "book:3", OLD_GENERATION, "accepted", 1000);
    // Another owner's or scope's unresolved rows do not fence either.
    db.row(&op(23), OTHER_OWNER, "notes.page.create", "book:3", GENERATION, "accepted", 1000);
    db.row(&op(24), OWNER, "notes.page.create", "chapter:5", GENERATION, "issued", 60_000);
    let first = issuance(&op(25), OWNER, "notes.page.create", "book:3", false);
    let Issued::Committed(_) = db.write(|w| w.issue_creation_operation(&first)) else { panic!("issued") };
    // Now the unused current row fences the next exclusive preparation.
    let second = issuance(&op(26), OWNER, "notes.page.create", "book:3", false);
    let Issued::Unresolved { accepted, unused } = db.write(|w| w.issue_creation_operation(&second)) else { panic!("fenced") };
    assert_eq!((accepted, unused), (0, 1));
    // An accepted unresolved row fences beyond its admission deadline.
    db.row(&op(30), OWNER, "notes.page.create", "book:3", GENERATION, "accepted", -1);
    let Issued::Unresolved { accepted, unused } = db.write(|w| w.issue_creation_operation(&second)) else { panic!("fenced") };
    assert_eq!((accepted, unused), (1, 1));
    // An ordinary issuance of an open type asked exclusive is fenced too;
    // asked ordinary, it is not.
    db.row(&op(27), OWNER, "settings.tag.create", "tags", GENERATION, "issued", 60_000);
    let asked = issuance(&op(28), OWNER, "settings.tag.create", "tags", true);
    assert!(matches!(db.write(|w| w.issue_creation_operation(&asked)), Issued::Unresolved { .. }));
    let open = issuance(&op(29), OWNER, "settings.tag.create", "tags", false);
    assert!(matches!(db.write(|w| w.issue_creation_operation(&open)), Issued::Committed(_)));
    let withheld = format!("SELECT COUNT(*) FROM creation_operations WHERE operation_id IN ('{}', '{}')", op(26), op(28));
    assert_eq!(db.count(&withheld), 0);
}

#[test]
fn issuance_removes_a_bounded_batch_of_expired_unused_rows_only() {
    let mut db = Db::new();
    for n in 0..30u8 {
        db.row(&op(100 + n), OTHER_OWNER, "settings.tag.create", "tags", GENERATION, "issued", -1);
    }
    db.row(&op(200), OTHER_OWNER, "settings.tag.create", "tags", GENERATION, "accepted", -1);
    let request = issuance(&op(201), OWNER, "settings.tag.create", "tags", false);
    let Issued::Committed(_) = db.write(|w| w.issue_creation_operation(&request)) else { panic!() };
    assert_eq!(db.count("SELECT COUNT(*) FROM creation_operations WHERE state = 'issued' AND owner_key LIKE '2%'"), 5);
    assert_eq!(db.count("SELECT COUNT(*) FROM creation_operations WHERE state = 'accepted'"), 1);
}

#[test]
fn recovery_keeps_the_outgoing_dispositions_and_changes_nothing() {
    let mut db = Db::new();
    let kind = "notes.chapter.create";
    db.row(&op(30), OWNER, kind, "book:3", GENERATION, "issued", 60_000);
    db.row(&op(31), OWNER, kind, "book:3", GENERATION, "accepted", -1);
    db.row(&op(32), OWNER, kind, "book:3", GENERATION, "issued", -1);
    db.row(&op(33), OWNER, kind, "book:3", GENERATION, "committed", 60_000);
    db.row(&op(34), OWNER, kind, "book:3", GENERATION, "rejected", 60_000);
    db.row(&op(35), OWNER, kind, "book:3", GENERATION, "closed", 60_000);
    db.row(&op(36), OWNER, kind, "book:3", OLD_GENERATION, "accepted", 60_000);
    db.row(&op(37), OTHER_OWNER, kind, "book:3", GENERATION, "issued", 60_000);
    let snapshot = |db: &Db| {
        db.conn()
            .prepare("SELECT operation_id, state, admission_deadline, payload_fingerprint, updated_at FROM creation_operations ORDER BY 1")
            .unwrap()
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, Option<String>>(3)?, row.get::<_, i64>(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let rows = snapshot(&db);
    let mut look = |n: u8, owner: &str, scope: &str| db.write(|w| w.creation_recovery(&recovery(&op(n), owner, kind, scope)));
    match look(30, OWNER, "book:3") {
        Recovered::Eligible(standing, recoverable) => {
            assert_eq!(standing.disposition, "issued");
            assert!(!recoverable.bound());
        }
        other => panic!("{other:?}"),
    }
    match look(31, OWNER, "book:3") {
        Recovered::Eligible(standing, recoverable) => {
            assert_eq!(standing.disposition, "accepted");
            assert!(recoverable.bound(), "accepted after its admission deadline stays eligible");
        }
        other => panic!("{other:?}"),
    }
    for (n, disposition) in [(32, "expired"), (33, "committed"), (34, "rejected"), (35, "closed"), (36, "historical")] {
        match look(n, OWNER, "book:3") {
            Recovered::Status(standing) => assert_eq!(standing.disposition, disposition),
            other => panic!("{n}: {other:?}"),
        }
    }
    assert!(matches!(look(37, OWNER, "book:3"), Recovered::NotFound), "another owner's row is concealed");
    assert!(matches!(look(38, OWNER, "book:3"), Recovered::NotFound), "a missing row");
    // Recovery changed none of the rows it looked at.
    assert_eq!(snapshot(&db), rows);
    // Another scope or type than the row's: not found, as the outgoing recovery.
    let mut db2 = Db::new();
    db2.row(&op(41), OWNER, kind, "book:3", GENERATION, "issued", 60_000);
    db2.conn().execute("INSERT INTO books (id, title, sort_order) VALUES (4, 'x', 1)", []).unwrap();
    assert!(matches!(db2.write(|w| w.creation_recovery(&recovery(&op(41), OWNER, kind, "book:4"))), Recovered::NotFound));
    assert!(matches!(
        db2.write(|w| w.creation_recovery(&recovery(&op(41), OWNER, "notes.page.create", "book:3"))),
        Recovered::NotFound
    ));
}

#[test]
fn recovery_scope_rules_follow_each_adapter() {
    let mut db = Db::new();
    // A Chapter's parent Book may be gone: recovery stays available.
    db.row(&op(50), OWNER, "notes.chapter.create", "book:99", GENERATION, "issued", 60_000);
    assert!(matches!(
        db.write(|w| w.creation_recovery(&recovery(&op(50), OWNER, "notes.chapter.create", "book:99"))),
        Recovered::Eligible(..)
    ));
    // Social Preparation needs its Release for every purpose.
    db.row(&op(51), OWNER, "releases.social-prep.activate", "releases/77/social-prep", GENERATION, "issued", 60_000);
    assert!(matches!(
        db.write(|w| w.creation_recovery(&recovery(&op(51), OWNER, "releases.social-prep.activate", "releases/77/social-prep"))),
        Recovered::ScopeNotFound
    ));
}
