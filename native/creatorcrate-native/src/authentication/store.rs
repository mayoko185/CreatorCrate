//! The authentication database: schema version 1, its one privately owned
//! connection, validation on opening and short write transactions.
//!
//! The database is its own SQLite file with its own `application_id` and
//! `user_version`; nothing here shares a connection, migration, journal
//! configuration or lifecycle with the application database. It uses
//! rollback (DELETE) journaling with `synchronous = EXTRA`, so a commit is
//! durable once the journal's removal is synchronized in its directory, and
//! keeps temporary content in memory. It is opened read/write without
//! creation, never following a symbolic link in its path, by an absolute
//! path that SQLite cannot read as a URI; an examination that must change
//! nothing opens it strictly read-only instead ([`inspect`]).

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};

use super::evidence::Identity;
use super::{AuthError, Fence, Installation, Object};

/// "CCAu": identifies a CreatorCrate authentication database.
pub(crate) const APPLICATION_ID: i32 = 0x4343_4175;
pub(crate) const SCHEMA_VERSION: i32 = 1;
/// How long one statement waits for the database's own lock before
/// reporting contention.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The retirement deadline every lock wait of an installation's connections
/// observes once the installation is bound to it ([`connect`],
/// [`Installation::bind_interruption`]); none until retirement sets it.
#[derive(Debug, Default)]
pub(crate) struct Interruption {
    #[cfg(test)]
    pub(crate) waiting: std::sync::atomic::AtomicBool,
    deadline: Mutex<Option<Instant>>,
}

impl Interruption {
    pub(crate) fn deadline(&self) -> Option<Instant> {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the deadline; an earlier one already set stays.
    pub(crate) fn interrupt_at(&self, deadline: Instant) {
        let mut held = self.deadline.lock().unwrap_or_else(PoisonError::into_inner);
        *held = Some(held.map_or(deadline, |earlier| earlier.min(deadline)));
    }
}

/// Schema version 1. A `STRICT` singleton authority and the persistent
/// sessions, each keeping the representations the existing implementation
/// writes: hex secrets and digests, encoded password hashes and ISO-8601
/// timestamp text, none reinterpreted here.
pub(super) const SCHEMA: &str = "
CREATE TABLE authority (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  installation TEXT NOT NULL CHECK (length(installation) = 32 AND installation NOT GLOB '*[^0-9a-f]*'),
  store TEXT NOT NULL CHECK (length(store) = 32 AND store NOT GLOB '*[^0-9a-f]*'),
  activation TEXT NOT NULL CHECK (activation IN ('eligible', 'retired')),
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  operator_username TEXT CHECK (operator_username IS NULL OR length(operator_username) > 0),
  password_hash TEXT CHECK (password_hash IS NULL OR length(password_hash) > 0),
  session_secret TEXT CHECK (session_secret IS NULL OR (length(session_secret) = 64 AND session_secret NOT GLOB '*[^0-9a-f]*')),
  csrf_pepper TEXT NOT NULL CHECK (length(csrf_pepper) = 64 AND csrf_pepper NOT GLOB '*[^0-9a-f]*'),
  generation INTEGER NOT NULL CHECK (generation >= 1),
  CHECK ((operator_username IS NULL) = (password_hash IS NULL)),
  CHECK (enabled = 0 OR (operator_username IS NOT NULL AND session_secret IS NOT NULL))
) STRICT;
CREATE TABLE sessions (
  id TEXT NOT NULL PRIMARY KEY CHECK (length(id) = 64 AND id NOT GLOB '*[^0-9a-f]*'),
  operator_username TEXT NOT NULL CHECK (length(operator_username) > 0),
  csrf_secret TEXT NOT NULL CHECK (length(csrf_secret) > 0),
  created_at TEXT NOT NULL CHECK (length(created_at) > 0),
  expires_at TEXT NOT NULL CHECK (length(expires_at) > 0),
  generation INTEGER NOT NULL CHECK (generation >= 1)
) STRICT, WITHOUT ROWID;
CREATE INDEX sessions_expiration ON sessions (expires_at);
";

/// The singleton authority as stored. Its `Debug` output names no secret,
/// hash or username.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Authority {
    pub(crate) installation: Identity,
    pub(crate) store: Identity,
    pub(crate) retired: bool,
    pub(crate) enabled: bool,
    pub(crate) operator_username: Option<String>,
    pub(crate) password_hash: Option<String>,
    pub(crate) session_secret: Option<String>,
    pub(crate) csrf_pepper: String,
    pub(crate) generation: i64,
}

impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authority")
            .field("installation", &self.installation)
            .field("store", &self.store)
            .field("retired", &self.retired)
            .field("enabled", &self.enabled)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Authority {
    /// Whether the record is internally consistent, as the schema's
    /// constraints require of every row.
    pub(super) fn consistent(&self) -> bool {
        let nonempty = |value: &Option<String>| value.as_ref().is_none_or(|value| !value.is_empty());
        self.generation >= 1
            && is_hex(&self.csrf_pepper, 64)
            && self.session_secret.as_ref().is_none_or(|secret| is_hex(secret, 64))
            && nonempty(&self.operator_username)
            && nonempty(&self.password_hash)
            && self.operator_username.is_some() == self.password_hash.is_some()
            && (!self.enabled || (self.operator_username.is_some() && self.session_secret.is_some()))
    }
}

/// The sanitized classification of a SQLite failure: codes only, never its
/// message, SQL or values.
pub(super) fn sqlite(object: Object, error: rusqlite::Error) -> AuthError {
    use rusqlite::ErrorCode;
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => match failure.code {
            // Only a read-only inspection meets a hot journal it may not roll
            // back: the database's standing depends on that journal.
            _ if failure.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK => AuthError::Questionable {
                object: Object::Journal,
                defect: super::layout::Defect::HotJournal,
            },
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => AuthError::Corrupt(object),
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => AuthError::Busy,
            _ if failure.extended_code == rusqlite::ffi::SQLITE_CANTOPEN_SYMLINK => AuthError::Questionable {
                object,
                defect: super::layout::Defect::SymbolicLink,
            },
            _ => AuthError::Sqlite { object, code: failure.extended_code },
        },
        _ => AuthError::Sqlite { object, code: -1 },
    }
}

/// Opens the existing database at `path` and configures the connection.
/// Opening may roll back a hot journal: the caller owns the installation.
///
/// With `interruption`, every wait of the connection for a lock, from its
/// first statement on (configuration, validation and a hot journal's
/// rollback included), ends at the interruption's deadline as well as at
/// the ordinary timeout: an authority under retirement never enters a new
/// lock wait past its drain. Without one the ordinary timeout alone bounds
/// them.
pub(super) fn connect(path: &Path, interruption: Option<&Arc<Interruption>>) -> Result<Connection, AuthError> {
    let object = Object::Database;
    // An absolute path never starts with `file:`, so the build's URI support
    // cannot apply to it; SQLITE_OPEN_URI is not requested either.
    if !path.is_absolute() {
        return Err(AuthError::Location(super::LocationError::NotAbsolute));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = Connection::open_with_flags(path, flags).map_err(|e| sqlite(object, e))?;
    match interruption {
        Some(interruption) => bound_busy_wait(&mut conn, Arc::clone(interruption))?,
        None => conn.busy_timeout(BUSY_TIMEOUT).map_err(|e| sqlite(object, e))?,
    }
    configure(&conn)?;
    verify_configuration(&conn)?;
    Ok(conn)
}

/// Opens the existing database at `path` strictly read-only, for an
/// examination that must change nothing: `SQLITE_OPEN_READ_ONLY`, so a hot
/// rollback journal is never rolled back (the first read reports it as
/// [`super::layout::Defect::HotJournal`]) and a zero-page database's journal
/// is never deleted (the reserved lock that deletion needs is refused on a
/// read-only descriptor); no journal-mode, synchronous or other persistent
/// pragma; `query_only`. Not an immutable opening: SQLite still honours a
/// hot journal by refusing to read past it, so an inconsistent snapshot is
/// never classified. Lock waits are bounded as [`connect`]'s.
pub(super) fn inspect(path: &Path, interruption: Option<&Arc<Interruption>>) -> Result<Connection, AuthError> {
    let object = Object::Database;
    if !path.is_absolute() {
        return Err(AuthError::Location(super::LocationError::NotAbsolute));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = Connection::open_with_flags(path, flags).map_err(|e| sqlite(object, e))?;
    match interruption {
        Some(interruption) => bound_busy_wait(&mut conn, Arc::clone(interruption))?,
        None => conn.busy_timeout(BUSY_TIMEOUT).map_err(|e| sqlite(object, e))?,
    }
    let failed = |e| sqlite(object, e);
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(failed)?;
    conn.pragma_update(None, "trusted_schema", false).map_err(failed)?;
    conn.pragma_update(None, "temp_store", "MEMORY").map_err(failed)?;
    conn.pragma_update(None, "query_only", true).map_err(failed)?;
    conn.pragma_update(None, "cache_size", CACHE_KIB).map_err(failed)?;
    let read = |name: &str| conn.pragma_query_value(None, name, |row| row.get::<_, i64>(0)).map_err(|e| sqlite(object, e));
    if read("trusted_schema")? != 0 || read("temp_store")? != 2 || read("query_only")? != 1 || read("cache_size")? != CACHE_KIB {
        return Err(AuthError::Configuration);
    }
    Ok(conn)
}

/// Bounds the connection's waits for a lock by `interruption` as well as by
/// the ordinary timeout: once its deadline has passed, a waiting statement
/// gives up at once (reported busy), so lock contention never holds the
/// authority's thread past that deadline.
fn bound_busy_wait(conn: &mut Connection, interruption: Arc<Interruption>) -> Result<(), AuthError> {
    let mut started = Instant::now();
    conn.busy_handler(Some(move |attempt: i32| {
        let now = Instant::now();
        // SQLite counts the attempts of one wait from zero.
        if attempt == 0 {
            started = now;
        }
        #[cfg(test)]
        interruption.waiting.store(true, std::sync::atomic::Ordering::Release);
        let limit = started + BUSY_TIMEOUT;
        let limit = interruption.deadline().map_or(limit, |deadline| deadline.min(limit));
        if now >= limit {
            return false;
        }
        std::thread::sleep((limit - now).min(Duration::from_millis(5)));
        true
    }))
    .map_err(|e| sqlite(Object::Database, e))
}

fn configure(conn: &Connection) -> Result<(), AuthError> {
    let failed = |e| sqlite(Object::Database, e);
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(failed)?;
    conn.pragma_update(None, "trusted_schema", false).map_err(failed)?;
    conn.pragma_update(None, "temp_store", "MEMORY").map_err(failed)?;
    // A database in WAL mode is refused rather than converted.
    let journal: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0)).map_err(failed)?;
    if journal.eq_ignore_ascii_case("wal") {
        return Err(AuthError::Questionable { object: Object::Database, defect: super::layout::Defect::WriteAheadLog });
    }
    conn.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get::<_, String>(0))
        .map_err(failed)?;
    conn.pragma_update(None, "synchronous", "EXTRA").map_err(failed)?;
    // The page cache the connection allowance counts (NAA-WP3-C4-D04):
    // 2,048,000 bytes (-2000 KiB) whatever the build's default, and spilling
    // of dirty pages enabled so a large transaction stays within it. The
    // boolean form sets only the flag, leaving the spill threshold as SQLite
    // opened it.
    conn.pragma_update(None, "cache_size", CACHE_KIB).map_err(failed)?;
    conn.pragma_update(None, "cache_spill", "ON").map_err(failed)?;
    Ok(())
}

/// The connection's page cache in SQLite's negative (KiB) form: 2,048,000
/// bytes, the page-cache share of the connection allowance.
pub(crate) const CACHE_KIB: i64 = -2000;

fn verify_configuration(conn: &Connection) -> Result<(), AuthError> {
    let object = Object::Database;
    let read = |name: &str| -> Result<String, AuthError> {
        conn.pragma_query_value(None, name, |row| row.get::<_, rusqlite::types::Value>(0))
            .map(|value| match value {
                rusqlite::types::Value::Integer(n) => n.to_string(),
                rusqlite::types::Value::Text(text) => text.to_ascii_lowercase(),
                _ => String::new(),
            })
            .map_err(|e| sqlite(object, e))
    };
    let cache = CACHE_KIB.to_string();
    let expected = [("journal_mode", "delete"), ("synchronous", "3"), ("temp_store", "2"), ("trusted_schema", "0"), ("cache_size", cache.as_str())];
    for (name, value) in expected {
        if read(name)? != value {
            return Err(AuthError::Configuration);
        }
    }
    // Reported as the spill threshold in pages while enabled, 0 while not.
    if matches!(read("cache_spill")?.parse::<i64>(), Ok(0) | Err(_)) {
        return Err(AuthError::Configuration);
    }
    Ok(())
}

/// What an opened database is.
pub(super) enum Shape {
    Authentication(Authority),
    /// Another kind of database (a foreign `application_id`).
    Foreign,
    /// A later schema version than this build supports.
    Unsupported,
}

/// What the stored authority and the largest session row hold, read by
/// SQLite from the records' headers: `octet_length` of a column is computed
/// without loading the value's content (`OPFLAG_BYTELENARG` in the bundled
/// SQLite 3.54.1), and the statement is a constant, so sizing builds no SQL
/// text and materializes neither record. Its own statement memory is
/// SQLite's, within the connection's allowance.
const SIZES: &str = "SELECT
  (SELECT coalesce(sum(octet_length(installation) + octet_length(store) + octet_length(activation)
          + coalesce(octet_length(operator_username), 0) + coalesce(octet_length(password_hash), 0)
          + coalesce(octet_length(session_secret), 0) + octet_length(csrf_pepper)), 0) FROM authority),
  (SELECT coalesce(max(octet_length(id) + octet_length(operator_username) + octet_length(csrf_secret)
          + octet_length(created_at) + octet_length(expires_at)), 0) FROM sessions),
  (SELECT encoding FROM pragma_encoding),
  (SELECT coalesce(sum(coalesce(octet_length(operator_username), 0)), 0) FROM authority)";

/// The stored sizes of the authority and of the largest session row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sizes {
    /// The authority record's text, in the database's encoding.
    pub(crate) authority: u64,
    /// The largest session row's text, in the database's encoding.
    pub(crate) session: u64,
    /// Whether the database's encoding is UTF-16, whose text becomes up to
    /// half as large again as UTF-8.
    pub(crate) utf16: bool,
    /// The operator's name within the authority, which every session row
    /// issued under it repeats.
    pub(crate) operator: u64,
}

impl Sizes {
    fn materialized(self, octets: u64) -> u64 {
        if self.utf16 { octets.saturating_add(octets.div_ceil(2)) } else { octets }
    }

    /// The bytes the authority's text holds once read.
    pub(crate) fn authority_bytes(self) -> u64 {
        self.materialized(self.authority)
    }

    /// The bytes the largest session row's text holds once read.
    pub(crate) fn session_bytes(self) -> u64 {
        self.materialized(self.session)
    }

    /// The bytes the operator's name holds once read.
    pub(crate) fn operator_bytes(self) -> u64 {
        self.materialized(self.operator)
    }

    /// What `text` adds to the authority's stored size in this database's
    /// encoding, as [`Sizes::authority_bytes`] counts it once read.
    pub(crate) fn text_bytes(self, text: &str) -> u64 {
        if self.utf16 { 3 * text.encode_utf16().count() as u64 } else { text.len() as u64 }
    }
}

/// [`Sizes`] of the database `conn` (a transaction's included), before
/// either record is read.
pub(crate) fn sizes(conn: &Connection) -> Result<Sizes, AuthError> {
    let (authority, session, encoding, operator): (i64, i64, String, i64) = conn
        .query_row(SIZES, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .map_err(|e| sqlite(Object::Database, e))?;
    Ok(Sizes {
        authority: authority.max(0) as u64,
        session: session.max(0) as u64,
        utf16: encoding.to_ascii_uppercase().starts_with("UTF-16"),
        operator: operator.max(0) as u64,
    })
}

/// The authority, read only if its text holds at most `limit` bytes once
/// read: `None` otherwise, nothing of it materialized.
pub(crate) fn read_authority_within(conn: &Connection, limit: u64) -> Result<Option<Authority>, AuthError> {
    if sizes(conn)?.authority_bytes() > limit {
        return Ok(None);
    }
    read_authority(conn).map(Some)
}

/// The length of the authority's persistent pepper: 64 lowercase hex
/// digits, as the schema's check constrains it.
pub(crate) const PEPPER_LEN: usize = 64;

/// The authority's persistent pepper, copied into fixed storage that is
/// cleared once dropped.
pub(crate) struct Pepper(zeroize::Zeroizing<[u8; PEPPER_LEN]>);

impl Pepper {
    pub(crate) fn as_str(&self) -> &str {
        // Only lowercase hex digits are ever copied in (`read_pepper`).
        std::str::from_utf8(self.0.as_slice()).unwrap_or_default()
    }
}

/// The authority's persistent pepper alone, read in place from the one
/// authority row and copied into fixed storage: nothing else of the
/// authority is materialized, so what the read holds never depends on the
/// authority's size, which authority-changing operations may grow. SQLite's
/// own copies of the record are the authority's standing ones.
pub(crate) fn read_pepper(conn: &Connection) -> Result<Pepper, AuthError> {
    let object = Object::Database;
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM authority", [], |row| row.get(0))
        .map_err(|e| sqlite(object, e))?;
    if rows != 1 {
        return Err(AuthError::Inconsistent);
    }
    let mut pepper = Pepper(zeroize::Zeroizing::new([0; PEPPER_LEN]));
    let copied = conn
        .query_row("SELECT csrf_pepper FROM authority WHERE id = 1", [], |row| {
            Ok(match row.get_ref(0)? {
                rusqlite::types::ValueRef::Text(text)
                    if text.len() == PEPPER_LEN && text.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
                {
                    pepper.0.copy_from_slice(text);
                    true
                }
                _ => false,
            })
        })
        .optional()
        .map_err(|e| sqlite(object, e))?;
    match copied {
        Some(true) => Ok(pepper),
        _ => Err(AuthError::Inconsistent),
    }
}

/// Validates the opened database's identification, schema and authority.
/// With `limit`, the authority is read only if its text holds at most that
/// many bytes once read; a larger one is refused as
/// [`AuthError::Oversized`], unread: a resource limit, never damage.
pub(super) fn validate(conn: &Connection, limit: Option<u64>) -> Result<Shape, AuthError> {
    let object = Object::Database;
    let pragma = |name: &str| -> Result<i64, AuthError> {
        conn.pragma_query_value(None, name, |row| row.get(0)).map_err(|e| sqlite(object, e))
    };
    let application_id = pragma("application_id")?;
    let version = pragma("user_version")?;
    if application_id != i64::from(APPLICATION_ID) {
        return Ok(Shape::Foreign);
    }
    if version > i64::from(SCHEMA_VERSION) {
        return Ok(Shape::Unsupported);
    }
    if version != i64::from(SCHEMA_VERSION) || schema_of(conn)? != reference()? {
        return Err(AuthError::Corrupt(object));
    }
    if let Some(limit) = limit {
        let bytes = sizes(conn)?.authority_bytes();
        if bytes > limit {
            return Err(AuthError::Oversized { bytes });
        }
    }
    let authority = read_authority(conn)?;
    // Every session belongs to the current or an earlier authentication
    // generation.
    let later: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE generation > ?1)",
            [authority.generation],
            |row| row.get(0),
        )
        .map_err(|e| sqlite(object, e))?;
    if later {
        return Err(AuthError::Inconsistent);
    }
    Ok(Shape::Authentication(authority))
}

type SchemaRows = Vec<(String, String, String, Option<String>)>;

fn schema_of(conn: &Connection) -> Result<SchemaRows, AuthError> {
    let object = Object::Database;
    let mut statement = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")
        .map_err(|e| sqlite(object, e))?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .map_err(|e| sqlite(object, e))?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| sqlite(object, e))
}

/// The schema as [`SCHEMA`] creates it, read back from a private in-memory
/// database, so the comparison is with SQLite's own record of it.
fn reference() -> Result<SchemaRows, AuthError> {
    let conn = Connection::open_in_memory().map_err(|e| sqlite(Object::Database, e))?;
    conn.execute_batch(SCHEMA).map_err(|e| sqlite(Object::Database, e))?;
    schema_of(&conn)
}

/// The installation and store identities of the one eligible authority, or
/// `None` if it is retired; only fixed-size fields are read (the schema
/// bounds each), so the confirmation a transaction begins with materializes
/// none of the authority's variable text.
fn identity(conn: &Connection) -> Result<Option<(Identity, Identity)>, AuthError> {
    let object = Object::Database;
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM authority", [], |row| row.get(0))
        .map_err(|e| sqlite(object, e))?;
    if rows != 1 {
        return Err(AuthError::Inconsistent);
    }
    let (installation, store, activation): (String, String, String) = conn
        .query_row("SELECT installation, store, activation FROM authority WHERE id = 1", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()
        .map_err(|e| sqlite(object, e))?
        .ok_or(AuthError::Inconsistent)?;
    let installation = Identity::parse(&installation).ok_or(AuthError::Inconsistent)?;
    let store = Identity::parse(&store).ok_or(AuthError::Inconsistent)?;
    match activation.as_str() {
        "eligible" => Ok(Some((installation, store))),
        "retired" => Ok(None),
        _ => Err(AuthError::Inconsistent),
    }
}

pub(super) fn read_authority(conn: &Connection) -> Result<Authority, AuthError> {
    let object = Object::Database;
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM authority", [], |row| row.get(0))
        .map_err(|e| sqlite(object, e))?;
    if rows != 1 {
        return Err(AuthError::Inconsistent);
    }
    let row = conn
        .query_row(
            "SELECT installation, store, activation, enabled, operator_username, password_hash,
                    session_secret, csrf_pepper, generation
             FROM authority WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|e| sqlite(object, e))?
        .ok_or(AuthError::Inconsistent)?;
    let (installation, store, activation, enabled, operator_username, password_hash, session_secret, csrf_pepper, generation) = row;
    let authority = Authority {
        installation: Identity::parse(&installation).ok_or(AuthError::Inconsistent)?,
        store: Identity::parse(&store).ok_or(AuthError::Inconsistent)?,
        retired: match activation.as_str() {
            "eligible" => false,
            "retired" => true,
            _ => return Err(AuthError::Inconsistent),
        },
        enabled: match enabled {
            0 => false,
            1 => true,
            _ => return Err(AuthError::Inconsistent),
        },
        operator_username,
        password_hash,
        session_secret,
        csrf_pepper,
        generation,
    };
    if !authority.consistent() {
        return Err(AuthError::Inconsistent);
    }
    Ok(authority)
}

/// Establishes schema version 1 and `authority` in the empty database
/// `conn` in one transaction.
pub(super) fn establish(conn: &mut Connection, authority: &Authority) -> Outcome<()> {
    establish_with(conn, authority, |_| Ok(()))
}

/// [`establish`], with `then` run in the same transaction once the authority
/// is inserted: what it adds commits or rolls back with the authority.
pub(super) fn establish_with<T>(
    conn: &mut Connection,
    authority: &Authority,
    then: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError>,
) -> Outcome<T> {
    attempt(conn, |tx| {
        let object = Object::Database;
        let empty: bool = tx
            .query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)", [], |row| row.get(0))
            .map_err(|e| sqlite(object, e))?;
        let version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| sqlite(object, e))?;
        if !empty || version != 0 {
            return Err(AuthError::Inconsistent);
        }
        tx.pragma_update(None, "application_id", APPLICATION_ID).map_err(|e| sqlite(object, e))?;
        tx.execute_batch(SCHEMA).map_err(|e| sqlite(object, e))?;
        tx.execute(
            "INSERT INTO authority (id, installation, store, activation, enabled, operator_username,
                                    password_hash, session_secret, csrf_pepper, generation)
             VALUES (1, ?1, ?2, 'eligible', ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                authority.installation.hex(),
                authority.store.hex(),
                authority.enabled,
                authority.operator_username,
                authority.password_hash,
                authority.session_secret,
                authority.csrf_pepper,
                authority.generation,
            ],
        )
        .map_err(|e| sqlite(object, e))?;
        let value = then(tx)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION).map_err(|e| sqlite(object, e))?;
        Ok(value)
    })
}

/// How a write transaction ended.
#[derive(Debug)]
pub(crate) enum Outcome<T> {
    Committed(T),
    /// Certainly not committed: an explicit rollback of the still-open
    /// transaction succeeded and left none open.
    RolledBack(AuthError),
    /// Not established either way: the commit was issued and its outcome is
    /// not known, or a failed transaction's rollback was not confirmed (it
    /// may still be open, or have ended some other way). The connection is
    /// fenced; the mutation's effect is reconciled by its owner before any
    /// reliance on it or retry.
    Uncertain(AuthError),
}

/// Rolls back the open transaction of `conn` explicitly: `RolledBack` only
/// when one was open, the rollback succeeded and none is open after it.
fn roll_back<T>(conn: &Connection, error: AuthError) -> Outcome<T> {
    if conn.is_autocommit() {
        // No transaction is open to roll back: it ended another way.
        return Outcome::Uncertain(error);
    }
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::RollbackFails) {
        return Outcome::Uncertain(error);
    }
    match conn.execute_batch("ROLLBACK") {
        Ok(()) if conn.is_autocommit() => Outcome::RolledBack(error),
        _ => Outcome::Uncertain(error),
    }
}

/// Runs `body` in one `BEGIN IMMEDIATE` transaction. Every failure is
/// rolled back explicitly, and is reported as rolled back only when that
/// rollback is confirmed; the transaction guard's own rollback on drop
/// discards its result, so it never establishes anything.
fn attempt<T>(
    conn: &mut Connection,
    body: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError>,
) -> Outcome<T> {
    let object = Object::Database;
    let refused = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => return complete(tx, body),
        Err(e) => sqlite(object, e),
    };
    // A refused BEGIN normally leaves no transaction open.
    if conn.is_autocommit() { Outcome::RolledBack(refused) } else { roll_back(conn, refused) }
}

/// Runs `body` in the begun transaction `tx` and commits it.
fn complete<T>(
    tx: rusqlite::Transaction<'_>,
    body: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError>,
) -> Outcome<T> {
    let object = Object::Database;
    let value = match body(&tx) {
        Ok(value) => value,
        Err(error) => return roll_back(&tx, error),
    };
    // COMMIT is issued on the connection rather than through
    // `Transaction::commit`, whose failure path would roll back before the
    // connection's state could be read. SQLite keeps the transaction open
    // when COMMIT fails for contention; a failure that leaves none open may
    // have been applied.
    if let Err(e) = tx.execute_batch("COMMIT") {
        return roll_back(&tx, sqlite(object, e));
    }
    drop(tx);
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::CommitUnconfirmed) {
        return Outcome::Uncertain(AuthError::Sqlite { object, code: rusqlite::ffi::SQLITE_IOERR });
    }
    Outcome::Committed(value)
}

/// Closes `conn`, reporting a failure instead of ignoring it. On failure the
/// connection is returned unclosed.
///
/// SQLite refuses to close a connection while a prepared statement of it is
/// unfinalized (this build creates no blob handles or backups, the other
/// causes). A statement borrows its connection, so one still outstanding
/// while the connection is owned here by value can never be used again: its
/// destructor did not run. Such statements are finalized and the closure is
/// retried once, so closure is established rather than the connection kept
/// open for good.
pub(super) fn close(conn: Connection) -> Result<(), (Connection, AuthError)> {
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::CloseFails) {
        return Err((conn, AuthError::Busy));
    }
    match conn.close() {
        Ok(()) => Ok(()),
        Err((conn, _)) => {
            finalize_unreachable(&conn);
            conn.close().map_err(|(conn, e)| (conn, sqlite(Object::Database, e)))
        }
    }
}

/// Finalizes every prepared statement still outstanding on `conn`.
fn finalize_unreachable(conn: &Connection) {
    // SAFETY: `conn` is owned by the caller by value, so no `Statement`,
    // `Rows` or other borrow of it is alive: any statement SQLite still lists
    // belongs to a wrapper whose destructor never runs, and nothing finalizes
    // or uses it again. The handle stays valid while `conn` is borrowed, and
    // `sqlite3_finalize` always destroys its statement, so the loop ends.
    unsafe {
        let db = conn.handle();
        loop {
            let statement = rusqlite::ffi::sqlite3_next_stmt(db, std::ptr::null_mut());
            if statement.is_null() {
                break;
            }
            rusqlite::ffi::sqlite3_finalize(statement);
        }
    }
}

/// The open authentication store: the installation's one authentication
/// connection. It borrows the [`Installation`], so installation ownership
/// outlives it on every path, its closure and failures included.
pub(crate) struct AuthenticationStore<'a> {
    installation: &'a Installation,
    conn: Option<Connection>,
    authority: Authority,
    fenced: bool,
}

impl<'a> AuthenticationStore<'a> {
    pub(super) fn new(installation: &'a Installation, conn: Connection, authority: Authority) -> Self {
        AuthenticationStore { installation, conn: Some(conn), authority, fenced: false }
    }

    fn connection(&self) -> Result<&Connection, AuthError> {
        match &self.conn {
            Some(conn) if !self.fenced => Ok(conn),
            _ => Err(AuthError::Fenced(Fence::Commit)),
        }
    }

    /// The authority as validated when the store was opened.
    pub(crate) fn opened_authority(&self) -> &Authority {
        &self.authority
    }

    /// Reads the current authority, confirming it is still the opened
    /// store's eligible authority.
    pub(crate) fn authority(&self) -> Result<Authority, AuthError> {
        let current = read_authority(self.connection()?)?;
        if current.installation != self.authority.installation || current.store != self.authority.store || current.retired {
            return Err(AuthError::Inconsistent);
        }
        Ok(current)
    }

    /// Runs `body` in one short `BEGIN IMMEDIATE` transaction that first
    /// confirms the opened store's eligible authority. An uncertain commit
    /// fences the store and the installation: nothing further runs on this
    /// store, and nothing is admitted until the installation's standing is
    /// established again.
    pub(crate) fn transact<T>(
        &mut self,
        body: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError>,
    ) -> Outcome<T> {
        if let Err(error) = self.connection() {
            return Outcome::RolledBack(error);
        }
        let expected = (self.authority.installation, self.authority.store);
        let conn = self.conn.as_mut().expect("checked above");
        let outcome = attempt(conn, |tx| {
            if identity(tx)? != Some(expected) {
                return Err(AuthError::Inconsistent);
            }
            body(tx)
        });
        match &outcome {
            Outcome::Uncertain(_) => {
                self.fenced = true;
                self.installation.fence(Fence::Commit);
            }
            Outcome::RolledBack(AuthError::Inconsistent) => {
                self.fenced = true;
                self.installation.fence(Fence::Commit);
            }
            _ => {}
        }
        outcome
    }

    /// Closes the connection, checked. On failure the store is consumed all
    /// the same: the unclosed connection passes into the installation's
    /// custody, where nothing can use it, the installation stays connected
    /// and fenced, and its ownership is kept until a later closure of it
    /// succeeds ([`Installation::standing`]).
    pub(crate) fn close(mut self) -> Result<(), AuthError> {
        let conn = self.conn.take().expect("a store holds its connection until closed");
        self.installation.close_checked(conn)
    }

    /// The stored sizes ([`sizes`]): what an operation reserves before it
    /// reads either record.
    pub(crate) fn sizes(&self) -> Result<Sizes, AuthError> {
        sizes(self.connection()?)
    }

    /// Leaves a prepared statement unfinalized, so SQLite refuses the
    /// connection's first close.
    #[cfg(test)]
    pub(crate) fn obstruct_close(&self) {
        std::mem::forget(self.conn.as_ref().unwrap().prepare("SELECT 1").unwrap());
    }

    #[cfg(test)]
    pub(crate) fn raw(&self) -> &Connection {
        self.conn.as_ref().unwrap()
    }
}

impl Drop for AuthenticationStore<'_> {
    /// A store dropped without [`AuthenticationStore::close`] is closed the
    /// same checked way. Its connection is never simply dropped: SQLite's
    /// implicit close on drop discards a failure and leaves the connection
    /// open, so dropping alone would neither confirm closure nor keep
    /// custody of what stayed open.
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = self.installation.close_checked(conn);
        }
    }
}
