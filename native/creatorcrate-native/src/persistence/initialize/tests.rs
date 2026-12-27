//! The initializer against the repository's real migrations, owned copies of
//! them with controlled failures, and (in the `differential_` tests, which
//! need `CREATORCRATE_INIT_REFERENCE`) the Node.js reference written by
//! `tests/native-qualification/initializer-reference.mjs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::GENERATION_KEY;

/// The production migrations: `CREATORCRATE_MIGRATIONS`, or the
/// repository's `migrations/`.
fn migrations_dir() -> PathBuf {
    std::env::var_os("CREATORCRATE_MIGRATIONS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations"),
        PathBuf::from,
    )
}

/// The production migration filenames in byte order.
fn names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(migrations_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    names.sort();
    names
}

/// An owned copy of the first `count` production migrations, each file's
/// content replaced where `replace` names it.
fn copy(scratch: &Scratch, label: &str, count: usize, replace: &[(&str, String)]) -> PathBuf {
    let dir = scratch.subdir(label);
    for name in names().into_iter().take(count) {
        let original = std::fs::read(migrations_dir().join(&name)).unwrap();
        let content = replace
            .iter()
            .find(|(replaced, _)| *replaced == name)
            .map_or(original, |(_, content)| content.clone().into_bytes());
        std::fs::write(dir.join(&name), content).unwrap();
    }
    dir
}

/// A historical application database at `database`: the first `count`
/// production migrations applied by the initializer's own steps, as the
/// application of that time applied them. Initialization itself refuses an
/// incomplete inventory, so history is built beneath it.
fn history(scratch: &Scratch, database: &Path, count: usize) {
    let label = format!("history-{}", database.file_name().unwrap().to_str().unwrap());
    let migrations = read(&copy(scratch, &label, count, &[])).unwrap();
    let mut conn = open(database, Creation::Authorized).unwrap();
    let recorded = recorded(&conn).unwrap();
    assert_eq!(migrate(&mut conn, &migrations, &recorded).unwrap().len(), count - recorded.len());
}

/// The canonical repository migrations, whatever `CREATORCRATE_MIGRATIONS`
/// names.
fn repository_migrations() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations")
}

fn original(name: &str) -> String {
    std::fs::read_to_string(migrations_dir().join(name)).unwrap()
}

fn initialize_all(database: &Path, migrations: &Path) -> Result<Initialized, InitializeError> {
    initialize(database, migrations, Creation::Authorized, Installation::Authorized)
}

fn plain(database: &Path) -> Connection {
    Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap()
}

fn markers(database: &Path) -> Vec<(String, String)> {
    let conn = plain(database);
    let mut statement = conn
        .prepare("SELECT filename, applied_at FROM schema_migrations ORDER BY filename")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn generation(database: &Path) -> Option<String> {
    plain(database)
        .query_row("SELECT value FROM app_meta WHERE key = ?1", [GENERATION_KEY], |row| row.get(0))
        .ok()
}

fn exists(database: &Path, name: &str) -> bool {
    plain(database)
        .query_row("SELECT count(*) FROM sqlite_schema WHERE name = ?1", [name], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
        > 0
}

fn is_datetime(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b' ',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        })
}

#[test]
fn the_production_inventory_is_sixty_migrations_in_the_applications_order() {
    let names = names();
    assert_eq!(names.len(), 60);
    assert_eq!(names[0], "001_initial.sql");
    assert_eq!(names[59], "060_add_social_prep_creation_operations.sql");
    assert_eq!(order(names.clone()).unwrap(), names);
}

#[test]
fn the_required_inventory_is_the_repository_migrations() {
    // The inventory must name exactly the repository's migration files, in
    // the application's order; a migration added to one and not the other
    // fails here.
    let repository: Vec<String> = std::fs::read_dir(repository_migrations())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    let ordered = order(repository).unwrap();
    assert_eq!(ordered, inventory::REQUIRED.map(str::to_owned));
}

#[test]
fn a_historical_database_missing_060_is_refused_unchanged_and_completed_on_retry() {
    let scratch = Scratch::new();
    let database = scratch.path.join("hist-059.sqlite");
    history(&scratch, &database, 59);
    plain(&database)
        .execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
               VALUES (7, 'Kept', 'kept', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z');
             UPDATE schema_migrations SET applied_at = '2001-02-03 04:05:06';",
        )
        .unwrap();
    let historical = markers(&database);
    let existing = generation(&database).expect("049 created the generation");
    let without060 = copy(&scratch, "without-060", 59, &[]);
    for creation in [Creation::Authorized, Creation::Refused] {
        let refused = initialize(&database, &without060, creation, Installation::Authorized);
        assert!(
            matches!(&refused, Err(InitializeError::Incomplete { missing, after_migrating: false })
                if missing == &["060_add_social_prep_creation_operations.sql"]),
            "{refused:?}"
        );
        assert_eq!(markers(&database), historical, "nothing is applied or rewritten");
        assert_eq!(generation(&database).as_deref(), Some(existing.as_str()));
        assert!(!exists(&database, "social_prep_creation_operations"));
        assert!(!exists(&database, "native_operations"), "no candidate schema is installed");
        assert!(crate::persistence::Store::open(&database).is_err());
    }
    let retried = initialize(&database, &repository_migrations(), Creation::Refused, Installation::Authorized).unwrap();
    assert_eq!(retried.applied, ["060_add_social_prep_creation_operations.sql"]);
    assert_eq!(retried.generation, existing);
    assert_eq!(retried.candidate, Candidate::Installed);
    let recorded = markers(&database);
    assert_eq!(recorded.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), inventory::REQUIRED);
    assert_eq!(recorded[..59], historical[..], "applied markers keep their times");
    assert!(exists(&database, "social_prep_creation_operations"));
    let title: String = plain(&database)
        .query_row("SELECT title FROM projects WHERE id = 7", [], |r| r.get(0))
        .unwrap();
    assert_eq!(title, "Kept");
}

#[test]
fn a_fresh_installation_missing_any_required_migration_is_refused() {
    let scratch = Scratch::new();
    for omitted in [
        &["001_initial.sql"][..],
        &["034_make_project_options_deletable.sql", "049_add_creation_operations.sql"],
        &["060_add_social_prep_creation_operations.sql"],
    ] {
        let label = omitted[0].trim_end_matches(".sql");
        let dir = copy(&scratch, label, 60, &[]);
        for name in omitted {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        let database = scratch.path.join(format!("{label}.sqlite"));
        let refused = initialize_all(&database, &dir);
        assert!(
            matches!(&refused, Err(InitializeError::Incomplete { missing, after_migrating: false }) if missing == omitted),
            "{label}: {refused:?}"
        );
        assert!(!exists(&database, "schema_migrations"), "{label}: nothing is applied, not even the ledger");
        let completed = initialize_all(&database, &repository_migrations()).unwrap();
        assert_eq!(completed.applied, inventory::REQUIRED, "{label}");
    }
}

#[test]
fn required_migrations_are_recognized_only_by_their_exact_filenames() {
    let scratch = Scratch::new();
    let name = "060_add_social_prep_creation_operations.sql";
    // Sixty files, 060's content under another name: the count matches, the
    // inventory does not.
    let substituted = copy(&scratch, "substituted", 59, &[]);
    std::fs::write(substituted.join("060_add_social_prep_creation_operation.sql"), original(name)).unwrap();
    let database = scratch.path.join("substituted.sqlite");
    let refused = initialize_all(&database, &substituted);
    assert!(
        matches!(&refused, Err(InitializeError::Incomplete { missing, .. }) if missing == &[name]),
        "{refused:?}"
    );
    assert!(!exists(&database, "schema_migrations"));

    // Sixty markers, 060's renamed: the count matches, the exact name does not.
    let database = scratch.path.join("renamed.sqlite");
    initialize_all(&database, &repository_migrations()).unwrap();
    plain(&database)
        .execute("UPDATE schema_migrations SET filename = upper(filename) WHERE filename = ?1", [name])
        .unwrap();
    let before = markers(&database);
    assert_eq!(before.len(), 60);
    let refused = initialize_all(&database, &copy(&scratch, "first-59", 59, &[]));
    assert!(
        matches!(&refused, Err(InitializeError::Incomplete { missing, .. }) if missing == &[name]),
        "{refused:?}"
    );
    assert_eq!(markers(&database), before);

    // A migration that removes a required marker cannot report success.
    let database = scratch.path.join("unrecorded.sqlite");
    let erasing = copy(
        &scratch,
        "erasing",
        60,
        &[(name, format!("{}\nDELETE FROM schema_migrations WHERE filename = '001_initial.sql';\n", original(name)))],
    );
    let refused = initialize_all(&database, &erasing);
    assert!(
        matches!(&refused, Err(InitializeError::Incomplete { missing, after_migrating: true }) if missing == &["001_initial.sql"]),
        "{refused:?}"
    );
}

#[test]
fn an_applied_migration_needs_no_file() {
    let scratch = Scratch::new();
    let database = scratch.path.join("applied.sqlite");
    let first = initialize_all(&database, &repository_migrations()).unwrap();
    let recorded = markers(&database);
    for (label, absent) in [("without-010", "010_add_book_contents.sql"), ("without-060", "060_add_social_prep_creation_operations.sql")] {
        let dir = copy(&scratch, label, 60, &[]);
        std::fs::remove_file(dir.join(absent)).unwrap();
        let again = initialize(&database, &dir, Creation::Refused, Installation::Refused).unwrap();
        assert!(again.applied.is_empty(), "{label}");
        assert_eq!(again.candidate, Candidate::Current, "{label}");
        assert_eq!(again.generation, first.generation, "{label}");
        assert_eq!(markers(&database), recorded, "{label}: history kept, nothing reapplied");
    }
}

#[test]
fn a_fresh_database_receives_every_migration_its_generation_and_the_candidate_schema() {
    let scratch = Scratch::new();
    let database = scratch.path.join("fresh.sqlite");
    let first = initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(first.applied, names());
    assert_eq!(first.candidate, Candidate::Installed);
    assert!(crate::persistence::records::is_hex128(&first.generation));
    assert_eq!(generation(&database).as_deref(), Some(first.generation.as_str()));

    let recorded = markers(&database);
    assert_eq!(recorded.iter().map(|m| m.0.clone()).collect::<Vec<_>>(), names());
    assert!(recorded.iter().all(|m| is_datetime(&m.1)), "{:?}", recorded[0]);
    let conn = plain(&database);
    let journal: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0)).unwrap();
    assert_eq!(journal, "wal");
    let integrity: String = conn.pragma_query_value(None, "integrity_check", |r| r.get(0)).unwrap();
    assert_eq!(integrity, "ok");
    let violations: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(violations, 0);
    // The seeded Status catalogue passes the validator and holds no Archived.
    functions::register(&conn).unwrap();
    let (valid, archived): (f64, i64) = conn
        .query_row(
            "SELECT is_project_option_catalogue_v1_valid(value),
                    (SELECT count(*) FROM json_each(value, '$.entries') WHERE json_extract(value, '$.value') = 'archived')
             FROM app_meta WHERE key = 'project_options.status_catalogue'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((valid, archived), (1.0, 0));
    drop(conn);
    crate::persistence::Store::open_expecting(&database, &first.generation)
        .unwrap()
        .close()
        .unwrap();

    let second = initialize_all(&database, &migrations_dir()).unwrap();
    assert!(second.applied.is_empty());
    assert_eq!(second.candidate, Candidate::Current);
    assert_eq!(second.generation, first.generation, "never rotated");
    assert_eq!(markers(&database), recorded, "no marker is applied or rewritten again");
}

/// As a database of an earlier release, or a Backup of one, is completed.
#[test]
fn the_reference_data_is_established_once_and_where_it_is_missing() {
    let scratch = Scratch::new();
    let database = scratch.path.join("reference.sqlite");
    let presets = |database: &Path| -> i64 {
        plain(database).query_row("SELECT COUNT(*) FROM processing_presets WHERE system_key IS NOT NULL", [], |row| row.get(0)).unwrap()
    };
    initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(presets(&database), 9);
    plain(&database).execute_batch("DELETE FROM processing_presets").unwrap();
    initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(presets(&database), 0, "deleted ones stay deleted");
    plain(&database).execute_batch("DELETE FROM app_meta WHERE key = 'processing_presets.seed_version_2'").unwrap();
    let again = initialize_all(&database, &migrations_dir()).unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(presets(&database), 9);

    plain(&database)
        .execute_batch(
            "DELETE FROM app_meta WHERE key = 'processing_presets.seed_version_2';
             CREATE TRIGGER broken BEFORE UPDATE ON processing_presets BEGIN SELECT RAISE(ABORT, 'broken'); END;",
        )
        .unwrap();
    let refused = initialize_all(&database, &migrations_dir()).unwrap_err();
    assert_eq!(refused.stage(), "reference", "{refused}");
    assert!(refused.sqlite().is_some());
}

#[test]
fn a_missing_database_is_created_only_when_authorized() {
    let scratch = Scratch::new();
    let database = scratch.path.join("missing.sqlite");
    let refused = initialize(&database, &migrations_dir(), Creation::Refused, Installation::Authorized);
    assert!(matches!(refused, Err(InitializeError::Database(_))), "{refused:?}");
    assert!(!database.exists());
    // Store opening never creates it either.
    assert!(crate::persistence::Store::open(&database).is_err());
    assert!(!database.exists());
}

#[test]
fn an_absent_candidate_schema_is_installed_only_when_authorized() {
    let scratch = Scratch::new();
    let database = scratch.path.join("absent.sqlite");
    let refused = initialize(&database, &migrations_dir(), Creation::Authorized, Installation::Refused);
    assert!(
        matches!(refused, Err(InitializeError::Candidate(PersistenceError::SchemaMissing))),
        "{refused:?}"
    );
    // The application migrations stay committed; the Store refuses the
    // database until the candidate schema exists.
    assert_eq!(markers(&database).len(), 60);
    let generation = generation(&database).unwrap();
    assert!(matches!(
        crate::persistence::Store::open(&database),
        Err(PersistenceError::SchemaMissing)
    ));
    let installed = initialize(&database, &migrations_dir(), Creation::Refused, Installation::Authorized).unwrap();
    assert!(installed.applied.is_empty());
    assert_eq!(installed.candidate, Candidate::Installed);
    assert_eq!(installed.generation, generation);
}

#[test]
fn a_historical_database_upgrades_with_its_records_markers_and_generation() {
    let scratch = Scratch::new();
    let database = scratch.path.join("history.sqlite");
    // Through 033: no generation yet.
    history(&scratch, &database, 33);
    assert_eq!(generation(&database), None);
    let catalogue = r##"{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"},{"value":"archived","label":"Archived","color":"#888888"},{"value":"custom-x","label":"Custom Ä","color":["#123ABC"]}],"extra":{"k":[1,2.50]}}"##;
    plain(&database)
        .execute_batch(&format!(
            "INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
               VALUES (90, 'Gone', 'gone', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
             DELETE FROM projects WHERE id = 90;
             INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
               VALUES (7, 'Custom', 'custom', 'custom-x', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z');
             UPDATE app_meta SET value = '{catalogue}' WHERE key = 'project_options.status_catalogue';
             UPDATE schema_migrations SET applied_at = '2001-02-03 04:05:06';"
        ))
        .unwrap();
    let historical = markers(&database);
    assert_eq!(historical.len(), 33);

    let upgraded = initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(upgraded.applied, names()[33..]);
    assert_eq!(markers(&database)[..33], historical[..], "applied markers keep their times");
    let conn = plain(&database);
    let (title, status, sequence): (String, String, i64) = conn
        .query_row(
            "SELECT title, status, (SELECT seq FROM sqlite_sequence WHERE name = 'projects') FROM projects WHERE id = 7",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((title.as_str(), status.as_str(), sequence), ("Custom", "custom-x", 90));
    let filtered: String = conn
        .query_row("SELECT value FROM app_meta WHERE key = 'project_options.status_catalogue'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        filtered,
        r##"{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"},{"value":"custom-x","label":"Custom Ä","color":["#123ABC"]}],"extra":{"k":[1,2.50]}}"##,
        "034 removes only Archived, in order"
    );
}

#[test]
fn an_existing_generation_survives_later_migrations() {
    let scratch = Scratch::new();
    let database = scratch.path.join("generation.sqlite");
    // A partial migration history is never reported initialized.
    let partial = initialize_all(&database, &copy(&scratch, "m59", 59, &[]));
    assert!(matches!(partial, Err(InitializeError::Incomplete { .. })), "{partial:?}");
    history(&scratch, &database, 59);
    let through059 = generation(&database).expect("049 created the generation");
    let last = initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(last.applied, ["060_add_social_prep_creation_operations.sql"]);
    assert_eq!(last.generation, through059);
    assert_eq!(last.candidate, Candidate::Installed);
}

#[test]
fn a_failing_migration_commits_nothing_of_itself_and_a_retry_completes() {
    let scratch = Scratch::new();
    let database = scratch.path.join("failing.sqlite");
    let name = "050_add_note_creation_operations.sql";
    let failing = copy(
        &scratch,
        "failing",
        60,
        &[(name, format!("{}\nINSERT INTO no_such_table VALUES (1);\n", original(name)))],
    );
    let failed = initialize_all(&database, &failing);
    let Err(InitializeError::Migration { filename, .. }) = &failed else {
        panic!("{failed:?}");
    };
    assert_eq!(filename, name);
    let committed = markers(&database);
    assert_eq!(committed.len(), 49, "every earlier migration stays committed");
    assert!(!exists(&database, "note_creation_operations"), "nothing of 050 is committed");
    let generation = generation(&database).expect("049 committed the generation");

    let retried = initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(retried.applied, names()[49..]);
    assert_eq!(retried.generation, generation);
    assert_eq!(markers(&database)[..49], committed[..]);
}

#[test]
fn a_refused_marker_rolls_back_its_migration() {
    let scratch = Scratch::new();
    let database = scratch.path.join("marker.sqlite");
    let name = "060_add_social_prep_creation_operations.sql";
    let refusing = copy(
        &scratch,
        "refusing",
        60,
        &[(
            name,
            format!(
                "{}\nCREATE TRIGGER refuse_marker BEFORE INSERT ON schema_migrations WHEN NEW.filename = '{name}' \
                 BEGIN SELECT RAISE(ABORT, 'marker refused'); END;\n",
                original(name)
            ),
        )],
    );
    let failed = initialize_all(&database, &refusing);
    assert!(
        matches!(&failed, Err(InitializeError::Migration { filename, error }) if filename == name && error.to_string().contains("marker refused")),
        "{failed:?}"
    );
    assert_eq!(markers(&database).len(), 59);
    assert!(!exists(&database, "social_prep_creation_operations"));
    assert!(!exists(&database, "refuse_marker"));
    let retried = initialize_all(&database, &migrations_dir()).unwrap();
    assert_eq!(retried.applied, [name]);
}

#[test]
fn foreign_keys_are_off_inside_a_migration_and_restored_after_it() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(LEDGER).unwrap();
    let foreign_keys = |conn: &Connection| -> i64 {
        conn.pragma_query_value(None, "foreign_keys", |r| r.get(0)).unwrap()
    };
    let migration = |filename: &str, sql: &str| Migration { filename: filename.to_owned(), sql: sql.to_owned() };
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    // An orphan row is accepted only with foreign keys off.
    apply(
        &mut conn,
        &migration(
            "a.sql",
            "CREATE TABLE p (id INTEGER PRIMARY KEY);
             CREATE TABLE c (p INTEGER REFERENCES p (id));
             INSERT INTO c VALUES (5);",
        ),
    )
    .unwrap();
    assert_eq!(foreign_keys(&conn), 1, "restored after success");
    assert!(apply(&mut conn, &migration("b.sql", "INSERT INTO nope VALUES (1);")).is_err());
    assert_eq!(foreign_keys(&conn), 1, "restored after failure");
    conn.pragma_update(None, "foreign_keys", false).unwrap();
    apply(&mut conn, &migration("c.sql", "SELECT 1;")).unwrap();
    assert_eq!(foreign_keys(&conn), 0, "a previous off state is restored too");
    let filenames: Vec<String> = conn
        .prepare("SELECT filename FROM schema_migrations ORDER BY filename")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(filenames, ["a.sql", "c.sql"]);
}

#[test]
fn every_statement_of_a_migration_is_stepped_to_completion() {
    // A statement that returns rows still runs to its end, as `exec` runs
    // it: every row of the SELECT reaches the side effect.
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(LEDGER).unwrap();
    conn.execute_batch("CREATE TABLE t (n INTEGER); CREATE TABLE seen (n INTEGER);
                        CREATE TRIGGER s AFTER INSERT ON t BEGIN INSERT INTO seen VALUES (NEW.n); END;")
        .unwrap();
    let sql = "INSERT INTO t VALUES (1), (2), (3) RETURNING n; SELECT n FROM t;";
    apply(&mut conn, &Migration { filename: "r.sql".to_owned(), sql: sql.to_owned() }).unwrap();
    let seen: i64 = conn.query_row("SELECT count(*) FROM seen", [], |r| r.get(0)).unwrap();
    assert_eq!(seen, 3);
}

#[test]
fn migration_034_refuses_a_missing_or_invalid_status_catalogue() {
    let scratch = Scratch::new();
    for (label, fixture) in [
        (
            "invalid",
            r##"UPDATE app_meta SET value = '{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"},{"value":"tbd2","label":"TBD","color":"#AAAAAA"}]}' WHERE key = 'project_options.status_catalogue';"##,
        ),
        ("missing", "DELETE FROM app_meta WHERE key = 'project_options.status_catalogue';"),
    ] {
        let database = scratch.path.join(format!("{label}.sqlite"));
        history(&scratch, &database, 33);
        plain(&database).execute_batch(fixture).unwrap();
        let failed = initialize_all(&database, &migrations_dir());
        assert!(
            matches!(&failed, Err(InitializeError::Migration { filename, .. }) if filename == "034_make_project_options_deletable.sql"),
            "{label}: {failed:?}"
        );
        assert_eq!(markers(&database).len(), 33, "{label}");
        plain(&database)
            .execute_batch(
                r##"INSERT OR REPLACE INTO app_meta (key, value) VALUES ('project_options.status_catalogue',
                    '{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"}]}');"##,
            )
            .unwrap();
        assert_eq!(initialize_all(&database, &migrations_dir()).unwrap().applied.len(), 27, "{label}");
    }
}

#[test]
fn a_missing_or_malformed_generation_is_refused_and_never_replaced() {
    let scratch = Scratch::new();
    for (label, damage) in [
        (
            "malformed",
            "DROP TRIGGER app_meta_creation_generation_update;
             UPDATE app_meta SET value = 'NOT-A-GENERATION' WHERE key = 'creation_operation_generation';",
        ),
        (
            "missing",
            "DROP TRIGGER app_meta_creation_generation_delete;
             DELETE FROM app_meta WHERE key = 'creation_operation_generation';",
        ),
    ] {
        let database = scratch.path.join(format!("{label}.sqlite"));
        initialize_all(&database, &migrations_dir()).unwrap();
        plain(&database).execute_batch(damage).unwrap();
        let damaged = generation(&database);
        let refused = initialize_all(&database, &migrations_dir());
        assert!(
            matches!(refused, Err(InitializeError::Generation(PersistenceError::GenerationInvalid))),
            "{label}: {refused:?}"
        );
        assert_eq!(generation(&database), damaged, "{label}: left as it was");
        assert!(crate::persistence::Store::open(&database).is_err());
    }
}

/// The candidate schema's earlier shapes, as `persistence::schema` derives
/// them from the embedded SQL.
fn earlier_shapes() -> (String, String) {
    let earlier = schema::EFFECTS_SQL.replacen(
        "CHECK (effect IN ('publish', 'copy', 'move', 'replace', 'capture', 'remove', 'create_directory'))",
        "CHECK (effect IN ('publish', 'copy', 'move', 'replace', 'capture', 'remove'))",
        1,
    );
    assert_ne!(earlier, schema::EFFECTS_SQL);
    let prior = earlier[..earlier.find("-- registration identities (REG-05):").unwrap()].to_owned();
    (prior, earlier)
}

const OTHER_GENERATION: &str = "ffffffffffffffffffffffffffffffff";

fn historical_operation(database: &Path) {
    plain(database)
        .execute(
            "INSERT INTO native_operations
               (operation_id, generation, label, root_label, private_dir, phase, outcome, created_at, updated_at)
             VALUES ('00000000000000000000000000000001', ?1, 'Archive', 'projects', 'op-1', 'settled', 'completed', 1, 2)",
            [OTHER_GENERATION],
        )
        .unwrap();
}

fn historical_generation(database: &Path) -> String {
    plain(database)
        .query_row("SELECT generation FROM native_operations", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn earlier_candidate_shapes_upgrade_and_keep_their_historical_records() {
    let scratch = Scratch::new();
    let (prior, identities) = earlier_shapes();
    for (label, sql) in [("prior", prior), ("identities", identities)] {
        let database = scratch.path.join(format!("{label}.sqlite"));
        let _ = initialize(&database, &migrations_dir(), Creation::Authorized, Installation::Refused);
        plain(&database).execute_batch(&sql).unwrap();
        historical_operation(&database);
        let upgraded = initialize(&database, &migrations_dir(), Creation::Refused, Installation::Refused).unwrap();
        assert_eq!(upgraded.candidate, Candidate::Upgraded, "{label}");
        assert_eq!(historical_generation(&database), OTHER_GENERATION, "{label}");
        let again = initialize_all(&database, &migrations_dir()).unwrap();
        assert_eq!(again.candidate, Candidate::Current, "{label}");
        assert_eq!(historical_generation(&database), OTHER_GENERATION, "{label}");
    }
}

#[test]
fn partial_or_incompatible_candidate_schemas_are_refused_unchanged() {
    let scratch = Scratch::new();
    let index = plain_index();
    for (label, damage) in [
        ("partial", "CREATE TABLE native_operations (operation_id TEXT);".to_owned()),
        ("index", format!("DROP INDEX {index};")),
        ("extra", "CREATE INDEX native_extra ON native_operations (label);".to_owned()),
    ] {
        let database = scratch.path.join(format!("{label}.sqlite"));
        let installation = if label == "partial" { Installation::Refused } else { Installation::Authorized };
        let _ = initialize(&database, &migrations_dir(), Creation::Authorized, installation);
        plain(&database).execute_batch(&damage).unwrap();
        let schema_before = native_objects(&database);
        let refused = initialize_all(&database, &migrations_dir());
        assert!(
            matches!(refused, Err(InitializeError::Candidate(PersistenceError::SchemaIncompatible(_)))),
            "{label}: {refused:?}"
        );
        assert_eq!(native_objects(&database), schema_before, "{label}");
    }
}

/// An index of the candidate schema.
fn plain_index() -> String {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(schema::EFFECTS_SQL).unwrap();
    conn.query_row(
        "SELECT name FROM sqlite_schema WHERE type = 'index' AND sql IS NOT NULL AND tbl_name LIKE 'native%' ORDER BY name LIMIT 1",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn native_objects(database: &Path) -> Vec<(String, Option<String>)> {
    plain(database)
        .prepare("SELECT name, sql FROM sqlite_schema WHERE tbl_name LIKE 'native%' ORDER BY name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn migration_files_are_read_before_the_database_is_written() {
    // A controlled filesystem wait: the first migration is a FIFO, so the
    // initializer blocks reading it. While it waits another connection takes
    // the write lock at once, so no write transaction is open (A19).
    let scratch = Scratch::new();
    let database = scratch.path.join("waiting.sqlite");
    initialize_all(&database, &migrations_dir()).unwrap();
    let dir = copy(&scratch, "waiting", 60, &[]);
    let fifo = dir.join("000_controlled_wait.sql");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let runner = {
        let (database, dir) = (database.clone(), dir.clone());
        std::thread::spawn(move || initialize_all(&database, &dir))
    };
    // Opening for writing returns once the initializer has opened it to read.
    let mut writer = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
    let probe = plain(&database);
    probe.busy_timeout(std::time::Duration::ZERO).unwrap();
    probe
        .execute_batch(
            "BEGIN IMMEDIATE;
             INSERT INTO app_meta (key, value) VALUES ('wp1_probe', 'written during the wait');
             COMMIT;",
        )
        .unwrap();
    drop(probe);
    std::io::Write::write_all(&mut writer, b"-- the controlled wait has ended\n").unwrap();
    drop(writer);
    let initialized = runner.join().unwrap().unwrap();
    assert_eq!(initialized.applied, ["000_controlled_wait.sql"]);
    let probe: String = plain(&database)
        .query_row("SELECT value FROM app_meta WHERE key = 'wp1_probe'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(probe, "written during the wait");
}

#[test]
fn an_unreadable_migration_fails_before_the_database_is_opened() {
    let scratch = Scratch::new();
    let dir = copy(&scratch, "unreadable", 3, &[]);
    std::fs::create_dir(dir.join("002a_directory.sql")).unwrap();
    let database = scratch.path.join("never.sqlite");
    let failed = initialize_all(&database, &dir);
    assert!(matches!(failed, Err(InitializeError::Migrations(_))), "{failed:?}");
    assert!(!database.exists(), "nothing is created before every file is read");
    let missing = initialize_all(&database, &scratch.path.join("no-such-dir"));
    assert!(matches!(missing, Err(InitializeError::Migrations(_))), "{missing:?}");
}

#[test]
fn order_follows_the_application_comparison_and_refuses_what_it_cannot_order() {
    let ordered = order(
        ["10_a.sql", "9_a.sql", "a.sql", "a_b.sql", "a-b.sql", "a.b.sql", "ab.sql", "a b.sql", "B.sql"]
            .map(str::to_owned)
            .to_vec(),
    )
    .unwrap();
    assert_eq!(
        ordered,
        ["9_a.sql", "10_a.sql", "a b.sql", "a_b.sql", "a-b.sql", "a.b.sql", "a.sql", "ab.sql", "B.sql"]
    );
    for names in [&["a.sql", "A.sql"][..], &["001_x.sql", "1_x.sql"], &["é.sql"], &["a+b.sql"]] {
        let refused = order(names.iter().map(|n| (*n).to_owned()).collect());
        assert!(matches!(refused, Err(InitializeError::Order(_))), "{names:?}");
    }
}

#[test]
fn the_sql_functions_follow_their_javascript_definitions() {
    let conn = Connection::open_in_memory().unwrap();
    functions::register(&conn).unwrap();
    let lower = |sql: &str| -> Value {
        conn.query_row(&format!("SELECT cc_js_lower({sql})"), [], |r| r.get(0)).unwrap()
    };
    let text = |s: &str| Value::Text(s.to_owned());
    assert_eq!(lower("NULL"), Value::Null);
    assert_eq!(lower("'ÀÉÎ K'"), text("àéî k"));
    assert_eq!(lower("'İ'"), text("i\u{307}"));
    assert_eq!(lower("'ΟΔΟΣ ΣΑ'"), text("οδος σα"));
    assert_eq!(lower("1"), text("1"));
    assert_eq!(lower("1e21"), text("1e+21"));
    assert_eq!(lower("1e-7"), text("1e-7"));
    assert_eq!(lower("0.000001"), text("0.000001"));
    assert_eq!(lower("-0.0"), text("0"));
    assert_eq!(lower("9007199254740993"), text("9007199254740992"));
    assert_eq!(lower("X''"), text(""));
    assert_eq!(lower("X'C3'"), text("\u{FFFD}"));
    let valid = |doc: &str| -> Value {
        conn.query_row("SELECT is_project_option_catalogue_v1_valid(?1)", [doc], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(valid(r#"{"version":1,"entries":[]}"#), Value::Real(1.0));
    assert_eq!(valid(r#"{"version":1,"entries":[],}"#), Value::Real(0.0));
    assert_eq!(valid(r##"{"version":1,"entries":[{"value":"a","label":"A","color":["#ABCDEF"]}]}"##), Value::Real(1.0));
    assert_eq!(
        valid(r##"{"version":1,"entries":[{"value":"a","label":"Ab","color":"#ABCDEF"},{"value":"b","label":"aB","color":"#ABCDEF"}]}"##),
        Value::Real(0.0)
    );
    let non_text: f64 = conn
        .query_row("SELECT is_project_option_catalogue_v1_valid(X'7B7D') + is_project_option_catalogue_v1_valid(NULL)", [], |r| r.get(0))
        .unwrap();
    assert_eq!(non_text, 0.0);
}

// ---------------------------------------------------------------------------
// Differential qualification against the Node.js reference.

fn reference() -> PathBuf {
    let dir = std::env::var_os("CREATORCRATE_INIT_REFERENCE")
        .expect("CREATORCRATE_INIT_REFERENCE names the Node.js reference directory");
    PathBuf::from(dir)
}

fn json(name: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(reference().join(name)).unwrap()).unwrap()
}

#[test]
#[ignore = "needs the Node.js reference (CREATORCRATE_INIT_REFERENCE)"]
fn differential_sql_functions_match_the_node_reference() {
    let conn = Connection::open_in_memory().unwrap();
    functions::register(&conn).unwrap();
    let cases = json("functions.json");
    let mut report = Vec::new();
    for group in ["lower", "catalogue"] {
        let (mut same, mut different) = (0, Vec::new());
        for case in cases[group].as_array().unwrap() {
            let expr = case["expr"].as_str().unwrap();
            let native = conn
                .query_row(&format!("SELECT typeof({expr}), hex({expr})"), [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string());
            let expected = match (case["type"].as_str(), case["hex"].as_str()) {
                (Some(t), Some(h)) => Ok((t.to_owned(), h.to_owned())),
                _ => Err(case["error"].as_str().unwrap_or("?").to_owned()),
            };
            match (&native, &expected) {
                (Ok(n), Ok(e)) if n == e => same += 1,
                (Err(_), Err(_)) => same += 1,
                _ => different.push(format!("{}: native {native:?} node {expected:?}", &expr[..expr.len().min(120)])),
            }
        }
        report.push(format!("{group}: {same} same, {} different", different.len()));
        report.extend(different.into_iter().take(10));
    }
    println!("{}", report.join("\n"));
    assert!(report.iter().all(|line| !line.contains("native ")), "{}", report.join("\n"));
}

/// The line `initializer-reference.mjs` writes for one code point.
fn lower_line(cp: u32) -> Option<String> {
    let c = char::from_u32(cp)?;
    let final_at = |s: String, last: bool| {
        let lowered: Vec<char> = s.to_lowercase().chars().collect();
        let at = if last { lowered.len() - 1 } else { 1 };
        if lowered[at] == 'ς' { '1' } else { '0' }
    };
    let bits: String = [
        final_at(format!("A{c}Σ"), true),
        final_at(format!("{c}Σ"), true),
        final_at(format!("AΣ{c}"), false),
        final_at(format!("AΣ{c}A"), false),
    ]
    .iter()
    .collect();
    // Through the SQL function's own path.
    let lower = super::functions::lower_utf16(&c.encode_utf16(&mut [0; 2]).to_vec());
    let lower = String::from_utf16(&lower).unwrap();
    assert_eq!(lower, c.to_string().to_lowercase());
    if bits == "0011" && lower == c.to_string() {
        return None;
    }
    let units: Vec<String> = lower.chars().map(|ch| format!("{:x}", u32::from(ch))).collect();
    Some(if lower == c.to_string() {
        format!("{cp:x} {bits}")
    } else {
        format!("{cp:x} {bits} {}", units.join(" "))
    })
}

#[test]
#[ignore = "needs the Node.js reference (CREATORCRATE_INIT_REFERENCE)"]
fn differential_lowercase_covers_every_code_point() {
    let node: BTreeSet<String> = std::fs::read_to_string(reference().join("lower.txt"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let native: BTreeSet<String> = (0..=0x10FFFF).filter_map(lower_line).collect();
    let only_native: Vec<&String> = native.difference(&node).take(10).collect();
    let only_node: Vec<&String> = node.difference(&native).take(10).collect();
    println!(
        "rust unicode {:?}; node {} lines, native {} lines; only native {only_native:?}; only node {only_node:?}",
        char::UNICODE_VERSION,
        node.len(),
        native.len()
    );
    assert!(only_native.is_empty() && only_node.is_empty());
}

#[test]
#[ignore = "needs the Node.js reference (CREATORCRATE_INIT_REFERENCE)"]
fn differential_migration_order_matches_the_node_reference() {
    let order_json = json("order.json");
    let names: Vec<&str> = order_json["names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
    let signs = order_json["signs"].as_str().unwrap().as_bytes();
    let (mut at, mut different) = (0, Vec::new());
    for i in 0..names.len() {
        for j in i + 1..names.len() {
            let native = match compare(names[i], names[j]).expect("supported names") {
                std::cmp::Ordering::Less => b'-',
                std::cmp::Ordering::Equal => b'0',
                std::cmp::Ordering::Greater => b'+',
            };
            if native != signs[at] {
                different.push(format!("{:?} {:?}: native {} node {}", names[i], names[j], native as char, signs[at] as char));
            }
            at += 1;
        }
    }
    assert_eq!(at, signs.len());
    let run: Vec<String> = order_json["runNames"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_owned()).collect();
    let applied: Vec<String> = order_json["applied"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_owned()).collect();
    let native_run = order(run).unwrap();
    println!("{at} pairs, {} different {:?}; run order same {}", different.len(), &different[..different.len().min(5)], native_run == applied);
    assert!(different.is_empty());
    assert_eq!(native_run, applied);
}

/// Every application object and row, values tagged by type; native
/// candidate objects are left out. Values the clock or the random
/// generation determines are replaced by placeholders: `datetime('now')`
/// texts, and the generation unless `exact_generation`.
fn dump(database: &Path, exact_generation: bool) -> Vec<String> {
    let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut lines = Vec::new();
    for pragma in ["user_version", "application_id", "journal_mode", "auto_vacuum", "encoding"] {
        let value: Value = conn.pragma_query_value(None, pragma, |r| r.get(0)).unwrap();
        lines.push(format!("pragma {pragma} {value:?}"));
    }
    let mut tables = Vec::new();
    let mut statement = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema WHERE tbl_name NOT LIKE 'native\\_%' ESCAPE '\\' ORDER BY type, name")
        .unwrap();
    let mut rows = statement.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let (kind, name, table, sql): (String, String, String, Option<String>) =
            (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap(), row.get(3).unwrap());
        if kind == "table" {
            tables.push(name.clone());
        }
        lines.push(format!("schema {kind} {name} {table} {:?}", sql.map(|s| s.replace('\r', ""))));
    }
    for table in tables {
        let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let mut rows = statement.query([]).unwrap();
        let mut table_lines = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut cells = Vec::new();
            let mut generation_row = false;
            for (i, column) in columns.iter().enumerate() {
                let cell = match row.get_ref(i).unwrap() {
                    ValueRef::Null => "NULL".to_owned(),
                    ValueRef::Integer(n) => format!("i{n}"),
                    ValueRef::Real(x) => format!("r{x:?}"),
                    ValueRef::Text(t) => {
                        let t = String::from_utf8_lossy(t);
                        if table == "app_meta" && column == "key" && t == GENERATION_KEY {
                            generation_row = true;
                        }
                        if is_datetime(&t) {
                            "<datetime>".to_owned()
                        } else if generation_row && column == "value" && !exact_generation {
                            "<generation>".to_owned()
                        } else {
                            format!("t{t:?}")
                        }
                    }
                    ValueRef::Blob(b) => format!("b{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
                };
                cells.push(cell);
            }
            table_lines.push(format!("row {table} {}", cells.join(" ")));
        }
        table_lines.sort();
        lines.extend(table_lines);
    }
    lines
}

fn assert_same_dump(native: &[String], node: &[String], label: &str) -> String {
    let first = (0..native.len().max(node.len())).find(|&i| native.get(i) != node.get(i));
    if let Some(i) = first {
        let cut = |s: Option<&String>| s.map_or("(none)".to_owned(), |s| s.chars().take(300).collect());
        panic!("{label}: line {i}\n native {}\n node   {}", cut(native.get(i)), cut(node.get(i)));
    }
    format!("{label}: {} lines identical", native.len())
}

#[test]
#[ignore = "needs the Node.js reference (CREATORCRATE_INIT_REFERENCE)"]
fn differential_databases_match_the_node_reference() {
    let databases = reference().join("databases");
    let node_json: serde_json::Value = serde_json::from_slice(&std::fs::read(databases.join("node.json")).unwrap()).unwrap();
    let scratch = Scratch::new();
    let mut report = Vec::new();

    let fresh = scratch.path.join("fresh.sqlite");
    let initialized = initialize_all(&fresh, &migrations_dir()).unwrap();
    assert_eq!(initialized.applied.len() as u64, node_json["fresh"]["markers"].as_u64().unwrap());
    report.push(assert_same_dump(&dump(&fresh, false), &dump(&databases.join("fresh.db"), false), "fresh"));

    for n in ["027", "033", "048", "059"] {
        let database = scratch.path.join(format!("hist-{n}.sqlite"));
        std::fs::copy(databases.join(format!("hist-{n}.db")), &database).unwrap();
        let before = markers(&database);
        let before_generation = generation(&database);
        let upgraded = initialize_all(&database, &migrations_dir()).unwrap();
        assert_eq!(upgraded.applied, names()[before.len()..], "{n}");
        assert_eq!(markers(&database)[..before.len()], before[..], "{n}: markers keep their times");
        if let Some(existing) = &before_generation {
            assert_eq!(&upgraded.generation, existing, "{n}: generation preserved");
        }
        let exact = before_generation.is_some();
        report.push(assert_same_dump(
            &dump(&database, exact),
            &dump(&databases.join(format!("hist-{n}-node.db")), exact),
            &format!("hist-{n} ({} markers, generation {})", before.len(), if exact { "exact" } else { "new" }),
        ));
        if n == "059" {
            std::fs::copy(&database, reference().join("native-hist-059.db")).unwrap();
        }
    }

    let invalid = scratch.path.join("invalid.sqlite");
    std::fs::copy(databases.join("hist-033-invalid.db"), &invalid).unwrap();
    let failed = initialize_all(&invalid, &migrations_dir());
    let node_failed = node_json["invalid"]["failed"].as_str().unwrap();
    assert!(
        matches!(&failed, Err(InitializeError::Migration { filename, .. }) if node_failed.contains(filename.as_str())),
        "{failed:?} / {node_failed}"
    );
    assert_eq!(markers(&invalid).len() as u64, node_json["invalid"]["markers"].as_u64().unwrap());
    report.push(format!("invalid catalogue: native and node both stop at 034 with {} markers", markers(&invalid).len()));
    report.push(format!(
        "node failure dispositions: 050 {} markers, table {}, retry {}; 060 marker {} markers, objects {}",
        node_json["failure050"]["markers"], node_json["failure050"]["tableAfterFailure"],
        node_json["failure050"]["markersAfterRetry"], node_json["marker060"]["markers"], node_json["marker060"]["objects"],
    ));
    std::fs::copy(&fresh, reference().join("native-fresh.db")).unwrap();
    println!("{}", report.join("\n"));
}
