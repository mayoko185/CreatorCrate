//! Native effect persistence in the application's existing SQLite database.
//!
//! The worker never runs migrations and never creates the database or its
//! tables: [`Store::open`] refuses a database whose configuration, candidate
//! schema or database generation is not what native writes require.
//!
//! Every write runs in one short `BEGIN IMMEDIATE` transaction that first
//! re-reads the database generation, so a write against a database that has
//! been replaced since the store was opened is refused, never adopted. The
//! generation check does not replace closing the store before a database
//! replacement. A transaction must never be held across filesystem, SMB,
//! codec or IPC work: [`Store::write`] takes a synchronous closure that may
//! only issue the typed statements of [`Write`].

pub mod legacy;
pub mod records;
pub mod registration;
mod schema;

use std::fmt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};

use records::{ItemRecord, OperationId, OperationRecord, Write};

/// The `app_meta` key of the existing database generation, rotated only when
/// a managed Restore adopts another database.
const GENERATION_KEY: &str = "creation_operation_generation";
/// The `app_meta` key of the token that binds this database to the reserved
/// native workspace, which holds the same token in its ownership marker. The
/// only `app_meta` key Rust writes. It is independent of the generation, so
/// it survives a generation rotation and travels with the database file.
pub const WORKSPACE_TOKEN_KEY: &str = "native_workspace_ownership_token";
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum PersistenceError {
    /// The database is not configured as the application configures it, or
    /// the connection would not accept the native settings.
    Configuration(String),
    /// None of the candidate tables exist.
    SchemaMissing,
    /// The candidate objects exist but differ from the embedded schema.
    SchemaIncompatible(String),
    /// The database generation is absent or malformed.
    GenerationInvalid,
    /// The database generation is not the one the store was opened for:
    /// it changed after the store was opened, or the database a store was
    /// opened against is not the generation its caller expected.
    GenerationMismatch,
    /// A typed write named a record that does not exist or is not in the
    /// required state; nothing in its transaction was committed.
    Conflict(String),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(detail) => write!(f, "database configuration refused: {detail}"),
            Self::SchemaMissing => f.write_str("native effect schema is not installed"),
            Self::SchemaIncompatible(detail) => {
                write!(f, "native effect schema is incompatible: {detail}")
            }
            Self::GenerationInvalid => f.write_str("database generation is missing or invalid"),
            Self::GenerationMismatch => {
                f.write_str("database generation is not the expected generation")
            }
            Self::Conflict(detail) => write!(f, "native record conflict: {detail}"),
            Self::Sqlite(err) => write!(f, "sqlite: {err}"),
        }
    }
}

impl std::error::Error for PersistenceError {}

impl From<rusqlite::Error> for PersistenceError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

/// The worker's single connection to the application database.
pub struct Store {
    conn: Connection,
    generation: String,
}

impl Store {
    /// Opens an existing database, applies the native connection settings and
    /// validates the configuration, candidate schema and generation.
    pub fn open(path: &Path) -> Result<Store, PersistenceError> {
        // No SQLITE_OPEN_CREATE: a missing database is an error, not a new file.
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure(&conn)?;
        schema::validate(&conn)?;
        let generation = read_generation(&conn)?;
        Ok(Store { conn, generation })
    }

    /// Opens the database only if it holds `generation`. A worker started
    /// for one database generation therefore never writes to the database a
    /// Restore has since put at the same path, however late it opens.
    pub fn open_expecting(path: &Path, generation: &str) -> Result<Store, PersistenceError> {
        let store = Store::open(path)?;
        if store.generation != generation {
            store.close()?;
            return Err(PersistenceError::GenerationMismatch);
        }
        Ok(store)
    }

    /// The database generation captured when the store was opened.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Runs `body` in one `BEGIN IMMEDIATE` transaction after confirming the
    /// captured generation is still current. Any error rolls back everything
    /// `body` wrote.
    pub fn write<T>(
        &mut self,
        body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>,
    ) -> Result<T, PersistenceError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if read_generation(&tx)? != self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let value = body(&Write::new(&tx, &self.generation))?;
        tx.commit()?;
        Ok(value)
    }

    pub fn operation(&self, id: &OperationId) -> Result<Option<OperationRecord>, PersistenceError> {
        records::read_operation(&self.conn, id)
    }

    pub fn items(&self, id: &OperationId) -> Result<Vec<ItemRecord>, PersistenceError> {
        records::read_items(&self.conn, id)
    }

    /// The unsettled operations of one recorded scope, of any generation.
    pub fn unsettled(
        &self,
        project_id: Option<i64>,
        root_label: &str,
    ) -> Result<Vec<OperationRecord>, PersistenceError> {
        records::read_unsettled(&self.conn, project_id, root_label)
    }

    /// A bounded batch of the unacknowledged settled operations of one
    /// recorded scope that may be notices ([`records::read_notices`]).
    pub fn notices(
        &self,
        project_id: Option<i64>,
        root_label: &str,
        notable: &[&str],
        restored: &str,
        after: Option<(i64, &OperationId)>,
        limit: u32,
    ) -> Result<Vec<OperationRecord>, PersistenceError> {
        records::read_notices(
            &self.conn, project_id, root_label, notable, restored, after, limit,
        )
    }

    /// The paths the unsettled operations of one recorded scope protect
    /// ([`records::PendingPath`]).
    pub fn pending(
        &self,
        project_id: Option<i64>,
        root_label: &str,
    ) -> Result<Vec<records::PendingPath>, PersistenceError> {
        records::read_pending(&self.conn, project_id, root_label)
    }

    /// The workspace ownership token, if the database holds one. A value
    /// that is not a well-formed token is refused, never treated as absent,
    /// so it can never lead to a new binding.
    pub fn workspace_token(&self) -> Result<Option<String>, PersistenceError> {
        read_workspace_token(&self.conn)
    }

    /// Persists a new workspace ownership token, before the workspace it
    /// binds exists. Refused with `Conflict` if the database already holds
    /// a token, or holds any native operation of `root_label`, which could
    /// only have used an earlier workspace: binding is for a database no
    /// native effect depends on yet, never a re-binding.
    pub fn bind_workspace(&mut self, root_label: &str) -> Result<String, PersistenceError> {
        self.write(|w| {
            if read_workspace_token(w.conn)?.is_some() {
                return Err(PersistenceError::Conflict(
                    "the database already holds a native workspace ownership token".into(),
                ));
            }
            let dependent: bool = w.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM native_operations
                                WHERE origin = 'native' AND root_label = ?1)",
                [root_label],
                |row| row.get(0),
            )?;
            if dependent {
                return Err(PersistenceError::Conflict(format!(
                    "native operations of root label {root_label} already exist, so a workspace they used existed before"
                )));
            }
            // SQLite seeds randomblob() from the operating system's randomness.
            let token: String =
                w.conn
                    .query_row("SELECT lower(hex(randomblob(32)))", [], |row| row.get(0))?;
            if !is_workspace_token(&token) {
                return Err(PersistenceError::Conflict(format!("malformed random token {token:?}")));
            }
            w.conn.execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
                [WORKSPACE_TOKEN_KEY, &token],
            )?;
            Ok(token)
        })
    }

    /// Closes the connection, reporting a close failure instead of ignoring
    /// it, so a caller that must release the database (before a Restore) knows
    /// whether it did.
    pub fn close(self) -> Result<(), PersistenceError> {
        self.conn.close().map_err(|(_, err)| err.into())
    }
}

fn configure(conn: &Connection) -> Result<(), PersistenceError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // The application creates the database in WAL mode, and the mode persists
    // in the file. Changing it here would change it for every connection, so
    // anything else is refused instead.
    let journal: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(PersistenceError::Configuration(format!(
            "journal_mode is {journal}, expected wal"
        )));
    }
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let foreign_keys: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    let synchronous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
    if foreign_keys != 1 || synchronous != 2 {
        return Err(PersistenceError::Configuration(format!(
            "foreign_keys={foreign_keys} synchronous={synchronous}"
        )));
    }
    Ok(())
}

fn read_generation(conn: &Connection) -> Result<String, PersistenceError> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            [GENERATION_KEY],
            |row| row.get(0),
        )
        .optional()?;
    match value {
        Some(value) if records::is_hex128(&value) => Ok(value),
        _ => Err(PersistenceError::GenerationInvalid),
    }
}

fn read_workspace_token(conn: &Connection) -> Result<Option<String>, PersistenceError> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            [WORKSPACE_TOKEN_KEY],
            |row| row.get(0),
        )
        .optional()?;
    match value {
        Some(token) if !is_workspace_token(&token) => Err(PersistenceError::Configuration(
            format!("{WORKSPACE_TOKEN_KEY} is not a well-formed token"),
        )),
        token => Ok(token),
    }
}

/// 64 lowercase hex digits, as project ownership tokens are.
pub fn is_workspace_token(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
pub(crate) mod tests;
