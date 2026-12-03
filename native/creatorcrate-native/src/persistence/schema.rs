//! Candidate schema compatibility.
//!
//! The embedded SQL is the single definition of the native tables. A database
//! is compatible only when it holds exactly the objects that SQL creates, as
//! SQLite itself records them, so every column, constraint and index counts
//! without a second hand-written description to keep in step.

use rusqlite::Connection;

use super::PersistenceError;

pub(super) const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");

const TABLES: [&str; 3] = [
    "native_operations",
    "native_operation_items",
    "native_registration_receipts",
];

/// `(type, name, table, sql)` of every object on the native tables. Carriage
/// returns are dropped so a checkout with CRLF line endings, on either side,
/// does not make an identical schema look different.
fn objects(conn: &Connection) -> rusqlite::Result<Vec<(String, String, String, Option<String>)>> {
    let mut statement = conn.prepare(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema
         WHERE tbl_name IN (?1, ?2, ?3) ORDER BY type, name",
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

pub(super) fn validate(conn: &Connection) -> Result<(), PersistenceError> {
    let actual = objects(conn)?;
    if actual.is_empty() {
        return Err(PersistenceError::SchemaMissing);
    }
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(EFFECTS_SQL)?;
    let expected = objects(&reference)?;
    if let Some(index) =
        (0..expected.len().max(actual.len())).find(|&i| expected.get(i) != actual.get(i))
    {
        let name = |list: &[(String, String, String, Option<String>)]| {
            list.get(index)
                .map_or("(none)".to_owned(), |o| format!("{} {}", o.0, o.1))
        };
        return Err(PersistenceError::SchemaIncompatible(format!(
            "expected {}, found {}",
            name(&expected),
            name(&actual)
        )));
    }
    Ok(())
}
