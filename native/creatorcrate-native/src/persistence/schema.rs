//! Candidate schema compatibility.
//!
//! The embedded SQL is the single definition of the native tables. A database
//! is compatible only when it holds exactly the objects that SQL creates, as
//! SQLite itself records them, so every column, constraint and index counts
//! without a second hand-written description to keep in step.
//!
//! One prior shape is recognised as well: exactly the objects the SQL
//! creates before its upgrade marker, a database from before registration
//! identities (REG-05). It can be read as it is, and the session's writer
//! upgrades it ([`upgrade`]); anything else, a partial upgrade included, is
//! incompatible.

use rusqlite::{Connection, TransactionBehavior};

use super::PersistenceError;

pub(super) const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");

/// The line that ends the prior schema; the statements after it are the
/// upgrade.
const UPGRADE_MARKER: &str = "-- registration identities (REG-05):";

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
    /// Exactly the schema before registration identities.
    Prior,
}

fn split() -> (&'static str, &'static str) {
    let at = EFFECTS_SQL
        .find(UPGRADE_MARKER)
        .expect("the candidate schema carries its upgrade marker");
    EFFECTS_SQL.split_at(at)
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
    if first_difference(&reference(split().0)?, &actual).is_none() {
        return Ok(Shape::Prior);
    }
    Err(PersistenceError::SchemaIncompatible(current))
}

/// Upgrades a prior-shape database to the current schema in one immediate
/// transaction, after confirming inside it that the database is still
/// `generation` and still prior: a concurrent writer that upgraded first
/// leaves nothing to do, and a database that changed shape or generation
/// meanwhile is refused with nothing written.
pub(super) fn upgrade(conn: &mut Connection, generation: &str) -> Result<(), PersistenceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::check_generation(&tx, generation)?;
    if validate(&tx)? == Shape::Prior {
        tx.execute_batch(split().1)?;
        if validate(&tx)? != Shape::Current {
            return Err(PersistenceError::SchemaIncompatible(
                "the registration identity upgrade did not produce the current schema".to_owned(),
            ));
        }
    }
    tx.commit()?;
    Ok(())
}
