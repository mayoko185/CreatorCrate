//! Candidate schema compatibility.
//!
//! The embedded SQL is the single definition of the native tables. A database
//! is compatible only when it holds exactly the objects that SQL creates, as
//! SQLite itself records them, so every column, constraint and index counts
//! without a second hand-written description to keep in step.
//!
//! Two earlier shapes are recognised as well, each exactly as the SQL
//! creates it with its item effect CHECK still the earlier list
//! ([`EARLIER_EFFECTS`], before L3-D1's `create_directory`): [`Shape::Prior`],
//! the objects before the upgrade marker, a database from before
//! registration identities (REG-05); and [`Shape::Identities`], every object
//! with that earlier CHECK. Either can be read as it is, and the session's
//! writer upgrades it ([`upgrade`]); anything else, a partial upgrade
//! included, is incompatible.
//!
//! **Effect widening.** SQLite cannot alter a CHECK constraint, and
//! rebuilding `native_operation_items` would rewrite the stored text of the
//! table it renames (and so its exact comparison) and re-point the foreign
//! key of `native_registration_identities`. The upgrade instead replaces,
//! in the table's stored definition, exactly the earlier CHECK with the
//! current one, the documented in-place procedure for a change that admits
//! every row the earlier definition admitted (`PRAGMA writable_schema`, then
//! a new schema version so every connection reads the definition again).
//! Nothing else of the definition, no row, index or foreign key changes, and
//! the result must then be exactly the current schema or the transaction
//! rolls back.

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::PersistenceError;

pub(super) const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");

/// The line that ends the prior schema; the statements after it are the
/// upgrade.
const UPGRADE_MARKER: &str = "-- registration identities (REG-05):";

/// The item effect CHECK of every schema before `create_directory`.
const EARLIER_EFFECTS: &str = "CHECK (effect IN ('publish', 'copy', 'move', 'replace', 'capture', 'remove'))";
/// The current item effect CHECK, which only adds `create_directory`.
const EFFECTS: &str = "CHECK (effect IN ('publish', 'copy', 'move', 'replace', 'capture', 'remove', 'create_directory'))";

const TABLES: [&str; 5] = [
    "native_operations",
    "native_operation_items",
    "native_registration_receipts",
    "native_registration_refusals",
    "native_registration_identities",
];

/// The schema shape a database holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    Current,
    /// Exactly the schema before registration identities, with the earlier
    /// effect CHECK.
    Prior,
    /// Exactly the current objects with the earlier effect CHECK.
    Identities,
}

fn split(sql: &str) -> (&str, &str) {
    let at = sql
        .find(UPGRADE_MARKER)
        .expect("the candidate schema carries its upgrade marker");
    sql.split_at(at)
}

/// The SQL of every object with the earlier effect CHECK.
fn earlier_sql() -> String {
    assert_eq!(
        EFFECTS_SQL.matches(EFFECTS).count(),
        1,
        "the candidate schema carries its effect CHECK exactly once"
    );
    EFFECTS_SQL.replacen(EFFECTS, EARLIER_EFFECTS, 1)
}

type Object = (String, String, String, Option<String>);

/// `(type, name, table, sql)` of every object on the native tables. Carriage
/// returns are dropped so a checkout with CRLF line endings, on either side,
/// does not make an identical schema look different.
fn objects(conn: &Connection) -> rusqlite::Result<Vec<Object>> {
    let mut statement = conn.prepare(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema
         WHERE tbl_name IN (?1, ?2, ?3, ?4, ?5) ORDER BY type, name",
    )?;
    statement
        .query_map(TABLES, |row| {
            let sql: Option<String> = row.get(3)?;
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                sql.map(|s| s.replace('\r', "")),
            ))
        })?
        .collect()
}

fn reference(sql: &str) -> Result<Vec<Object>, PersistenceError> {
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(sql)?;
    Ok(objects(&reference)?)
}

fn first_difference(expected: &[Object], actual: &[Object]) -> Option<String> {
    let index = (0..expected.len().max(actual.len())).find(|&i| expected.get(i) != actual.get(i))?;
    let name = |list: &[Object]| {
        list.get(index)
            .map_or("(none)".to_owned(), |o| format!("{} {}", o.0, o.1))
    };
    Some(format!("expected {}, found {}", name(expected), name(actual)))
}

/// The shape the database holds, or why it is incompatible.
pub(super) fn validate(conn: &Connection) -> Result<Shape, PersistenceError> {
    let actual = objects(conn)?;
    if actual.is_empty() {
        return Err(PersistenceError::SchemaMissing);
    }
    let Some(current) = first_difference(&reference(EFFECTS_SQL)?, &actual) else {
        return Ok(Shape::Current);
    };
    let earlier = earlier_sql();
    if first_difference(&reference(&earlier)?, &actual).is_none() {
        return Ok(Shape::Identities);
    }
    if first_difference(&reference(split(&earlier).0)?, &actual).is_none() {
        return Ok(Shape::Prior);
    }
    Err(PersistenceError::SchemaIncompatible(current))
}

/// Upgrades an earlier-shape database to the current schema in one
/// immediate transaction, after confirming inside it that the database is
/// still `generation` and still of an earlier shape: a prior one receives
/// the registration identities, then either has its effect CHECK widened. A
/// concurrent writer that upgraded first leaves nothing to do, and a
/// database that changed shape or generation meanwhile, or any step that
/// fails, leaves it with nothing written.
pub(super) fn upgrade(conn: &mut Connection, generation: &str) -> Result<(), PersistenceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::check_generation(&tx, generation)?;
    let mut shape = validate(&tx)?;
    if shape == Shape::Prior {
        tx.execute_batch(split(&earlier_sql()).1)?;
        shape = validate(&tx)?;
        if shape != Shape::Identities {
            return Err(PersistenceError::SchemaIncompatible(
                "the registration identity upgrade did not produce the identities schema".to_owned(),
            ));
        }
    }
    if shape == Shape::Identities {
        widen_effects(&tx)?;
        if validate(&tx)? != Shape::Current {
            return Err(PersistenceError::SchemaIncompatible(
                "the effect upgrade did not produce the current schema".to_owned(),
            ));
        }
    }
    tx.commit()?;
    Ok(())
}

/// Replaces exactly the earlier effect CHECK of `native_operation_items`'
/// stored definition with the current one (see "Effect widening"), in the
/// caller's transaction, and gives the schema a new version.
fn widen_effects(tx: &Transaction<'_>) -> Result<(), PersistenceError> {
    let version: i64 = tx.pragma_query_value(None, "schema_version", |row| row.get(0))?;
    tx.pragma_update(None, "writable_schema", true)?;
    let changed = tx.execute(
        "UPDATE sqlite_schema SET sql = replace(sql, ?1, ?2)
         WHERE type = 'table' AND name = 'native_operation_items' AND instr(sql, ?1) > 0",
        [EARLIER_EFFECTS, EFFECTS],
    );
    let disabled = tx.pragma_update(None, "writable_schema", false);
    if changed? != 1 {
        return Err(PersistenceError::SchemaIncompatible(
            "the item table does not carry the earlier effect CHECK".to_owned(),
        ));
    }
    disabled?;
    tx.pragma_update(None, "schema_version", version + 1)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO app_meta VALUES ('creation_operation_generation', '0123456789abcdef0123456789abcdef');";
    const GENERATION: &str = "0123456789abcdef0123456789abcdef";

    fn database(native: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch(DOMAIN).unwrap();
        conn.execute_batch(native).unwrap();
        conn
    }

    /// One operation and one item of every earlier effect, with a REG-05
    /// identity where the schema has the table, so the upgrade must keep
    /// rows, foreign keys and indexes as they are.
    fn populate(conn: &Connection, identities: bool) {
        conn.execute(
            "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir,
                 phase, created_at, updated_at)
             VALUES (?1, ?2, 'Archive', 7, 'project', 'op-x', 'executing', 1, 1)",
            ["a".repeat(32), GENERATION.to_owned()],
        )
        .unwrap();
        for (ordinal, effect) in ["publish", "copy", "move", "replace", "capture", "remove"].iter().enumerate() {
            conn.execute(
                "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending)
                 VALUES (?1, ?2, ?3, ?4, 'applied', 1)",
                rusqlite::params!["a".repeat(32), ordinal as i64, effect, format!("p{ordinal}")],
            )
            .unwrap();
        }
        if identities {
            conn.execute(
                "INSERT INTO native_registration_identities VALUES (?1, 1, 0, 'asset', 5)",
                ["a".repeat(32)],
            )
            .unwrap();
        }
    }

    fn rows(conn: &Connection) -> Vec<(u32, String, String)> {
        let mut statement = conn
            .prepare("SELECT ordinal, effect, path FROM native_operation_items ORDER BY ordinal")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn insert_directory(conn: &Connection, ordinal: u32) -> rusqlite::Result<usize> {
        conn.execute(
            "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending)
             VALUES (?1, ?2, 'create_directory', 'new', 'planned', 0)",
            rusqlite::params!["a".repeat(32), ordinal],
        )
    }

    #[test]
    fn the_current_and_both_earlier_shapes_are_recognised() {
        assert_eq!(validate(&database(EFFECTS_SQL)).unwrap(), Shape::Current);
        let earlier = earlier_sql();
        assert_eq!(validate(&database(&earlier)).unwrap(), Shape::Identities);
        assert_eq!(validate(&database(split(&earlier).0)).unwrap(), Shape::Prior);
        // The current effect CHECK without the identities is no shape any
        // worker ever produced.
        let hybrid = database(split(EFFECTS_SQL).0);
        assert!(matches!(validate(&hybrid), Err(PersistenceError::SchemaIncompatible(_))));
    }

    #[test]
    fn both_earlier_shapes_upgrade_in_place_keeping_their_records() {
        for (sql, identities) in [(earlier_sql(), true), (split(&earlier_sql()).0.to_owned(), false)] {
            let mut conn = database(&sql);
            populate(&conn, identities);
            let before = rows(&conn);
            // The earlier CHECK refuses the new effect.
            assert!(insert_directory(&conn, 9).is_err());
            upgrade(&mut conn, GENERATION).unwrap();
            assert_eq!(validate(&conn).unwrap(), Shape::Current);
            assert_eq!(rows(&conn), before);
            let identity: i64 = conn
                .query_row("SELECT count(*) FROM native_registration_identities", [], |row| row.get(0))
                .unwrap();
            assert_eq!(identity, i64::from(identities));
            // The widened CHECK admits the new effect and still refuses any
            // other value; the foreign keys and the database are intact.
            insert_directory(&conn, 9).unwrap();
            assert!(
                conn.execute(
                    "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending)
                     VALUES (?1, 10, 'mkdir', 'x', 'planned', 0)",
                    ["a".repeat(32)],
                )
                .is_err()
            );
            assert!(
                conn.execute(
                    "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending)
                     VALUES (?1, 0, 'create_directory', 'x', 'planned', 0)",
                    ["b".repeat(32)],
                )
                .is_err(),
                "the operation foreign key still holds"
            );
            let check: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
            assert_eq!(check, "ok");
            let violations: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0)).unwrap();
            assert_eq!(violations, 0);
            // An upgraded database is current: upgrading again changes nothing.
            upgrade(&mut conn, GENERATION).unwrap();
            assert_eq!(validate(&conn).unwrap(), Shape::Current);
        }
    }

    #[test]
    fn a_refused_upgrade_writes_nothing() {
        let mut conn = database(&earlier_sql());
        populate(&conn, true);
        let error = upgrade(&mut conn, &"f".repeat(32)).unwrap_err();
        assert!(matches!(error, PersistenceError::GenerationMismatch), "{error:?}");
        assert_eq!(validate(&conn).unwrap(), Shape::Identities);
        assert!(insert_directory(&conn, 9).is_err());

        // A table whose CHECK is neither list is no shape and is refused,
        // whatever an upgrade would replace.
        let other = earlier_sql().replacen(EARLIER_EFFECTS, "CHECK (effect IN ('publish'))", 1);
        let mut conn = database(&other);
        assert!(matches!(validate(&conn), Err(PersistenceError::SchemaIncompatible(_))));
        assert!(upgrade(&mut conn, GENERATION).is_err());
    }
}
