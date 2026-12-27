//! The database initializer: creates and upgrades the application database
//! from the existing SQL migration files, establishes the native candidate
//! schema, and confirms that the result is admitted by [`Store`]. It is the
//! only native code that runs migrations or may create the database; Store
//! opening never does either.
//!
//! **Migrations** keep the contract every existing application database was
//! migrated under. Every `*.sql` file of the migration directory is read
//! before the database is opened, so no file is read while a transaction is
//! open. The files are ordered as
//! `localeCompare(b, undefined, { numeric: true, sensitivity: 'base' })`
//! orders them ([`order`]). The `schema_migrations` ledger is created
//! where it is missing, a file is applied only when no row carries
//! its exact filename, and each pending file runs in its own transaction
//! together with its marker (`applied_at` from SQLite's `datetime('now')`),
//! with foreign keys disabled outside that transaction and restored to their
//! previous state after it, whether it committed or failed. A failure
//! leaves every earlier file committed and nothing of the failing one, so a
//! later run resumes with that file. The statements of a file run as
//! better-sqlite3's `exec` runs them, each stepped to completion.
//!
//! **Completeness.** The application's required migrations are a fixed
//! inventory of filenames ([`inventory::REQUIRED`]), not whatever the given
//! directory holds. Before any file is applied, every required migration
//! must be recorded under its exact filename or be among the files read;
//! otherwise nothing is applied and the missing names are reported. Before
//! success is reported, every required migration must be recorded under its
//! exact filename. A recorded migration whose file is absent stays recorded
//! and is never reapplied.
//!
//! **Generation.** The generation is the one migration 049 created; it is
//! read and validated, never written, so initialization neither creates a
//! replacement for a missing or malformed one nor rotates a valid one.
//!
//! **Candidate schema.** The exact candidate schema is installed only where
//! none of its objects exist and installation is authorized; a recognized
//! earlier shape is upgraded by the existing upgrade ([`schema::upgrade`]);
//! anything else is refused unchanged.
//!
//! **Reference data.** The system presets and the reference Watermark scale
//! map are established once for each version of them, in a transaction of
//! their own ([`super::presets::establish_reference`]), so a database that is
//! new, that an earlier release wrote or that a Restore staged holds them
//! before it is admitted.
//!
//! Initialization publishes no readiness and holds no lock beyond its own
//! transactions: its caller owns the installation exclusively while it runs
//! and admits the database only after it succeeded. A failure after some
//! migrations committed leaves them committed, as the application's
//! contract does; nothing else marks the database as uninitialized.

pub(super) mod catalogue;
pub mod functions;
pub(crate) mod inventory;
pub mod report;

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Batch, Connection, OpenFlags, TransactionBehavior};

use super::schema::{self, Shape};
use super::{PersistenceError, Store};

/// The migration ledger. `sqlite_schema` keeps the text a table was created
/// with, and existing application databases hold this one, so it is kept
/// exactly: every database records the same definition.
const LEDGER: &str = "
    CREATE TABLE IF NOT EXISTS schema_migrations (
      filename TEXT PRIMARY KEY,
      applied_at TEXT NOT NULL
    );
  ";
const MARKER: &str = "INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, datetime('now'))";

/// Whether initialization may create a missing database file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Creation {
    Authorized,
    /// The database must already exist.
    Refused,
}

/// Whether initialization may install the candidate schema where none of
/// its objects exist. An existing earlier shape is upgraded either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installation {
    Authorized,
    Refused,
}

/// What initialization did to the candidate schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Candidate {
    Installed,
    Upgraded,
    Current,
}

impl Candidate {
    pub fn name(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Upgraded => "upgraded",
            Self::Current => "current",
        }
    }
}

#[derive(Debug)]
pub struct Initialized {
    /// The database generation the Store was admitted for.
    pub generation: String,
    /// The migrations applied by this run, in order.
    pub applied: Vec<String>,
    pub candidate: Candidate,
}

#[derive(Debug)]
pub enum InitializeError {
    /// The migration directory or one of its files could not be read.
    Migrations(String),
    /// A migration filename outside the names whose order is established
    /// here, or two filenames the application's comparison does not order.
    Order(String),
    /// Required migrations, in inventory order, that are not recorded by
    /// their exact filenames: before applying, those whose files were not
    /// read either (nothing was applied); after applying
    /// (`after_migrating`), those still unrecorded.
    Incomplete { missing: Vec<&'static str>, after_migrating: bool },
    /// The database could not be opened, created, configured or closed.
    Database(PersistenceError),
    /// The migration failed; nothing of it was committed, every earlier one
    /// stays committed.
    Migration { filename: String, error: rusqlite::Error },
    /// The generation is missing or malformed after the migrations.
    Generation(PersistenceError),
    /// The candidate schema is absent without authority to install it,
    /// incompatible, or its installation or upgrade failed.
    Candidate(PersistenceError),
    /// The system presets or the reference scale map could not be established.
    Reference(PersistenceError),
    /// The Store did not admit the initialized database.
    Admission(PersistenceError),
}

impl InitializeError {
    pub fn stage(&self) -> &'static str {
        match self {
            Self::Migrations(_) => "migrations",
            Self::Order(_) => "order",
            Self::Incomplete { .. } => "inventory",
            Self::Database(_) => "database",
            Self::Migration { .. } => "migration",
            Self::Generation(_) => "generation",
            Self::Candidate(_) => "candidate",
            Self::Reference(_) => "reference",
            Self::Admission(_) => "admission",
        }
    }
}

impl fmt::Display for InitializeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Migrations(detail) => write!(f, "migrations unreadable: {detail}"),
            Self::Order(detail) => write!(f, "migration order not established: {detail}"),
            Self::Incomplete { missing, after_migrating: false } => write!(
                f,
                "{} required migration(s) neither recorded nor available to apply: {}",
                missing.len(),
                missing.join(", ")
            ),
            Self::Incomplete { missing, after_migrating: true } => write!(
                f,
                "{} required migration(s) not recorded after migrating: {}",
                missing.len(),
                missing.join(", ")
            ),
            Self::Database(error) => write!(f, "database: {}", Persistence(error)),
            Self::Migration { filename, error } => write!(f, "migration \"{filename}\" failed: {}", Sqlite(error)),
            Self::Generation(error) => write!(f, "generation: {}", Persistence(error)),
            Self::Candidate(error) => write!(f, "candidate schema: {}", Persistence(error)),
            Self::Reference(error) => write!(f, "reference data: {}", Persistence(error)),
            Self::Admission(error) => write!(f, "store admission: {}", Persistence(error)),
        }
    }
}

impl InitializeError {
    /// The SQLite error underneath, where there is one.
    pub fn sqlite(&self) -> Option<&rusqlite::Error> {
        match self {
            Self::Migration { error, .. }
            | Self::Database(PersistenceError::Sqlite(error))
            | Self::Generation(PersistenceError::Sqlite(error))
            | Self::Candidate(PersistenceError::Sqlite(error))
            | Self::Reference(PersistenceError::Sqlite(error))
            | Self::Admission(PersistenceError::Sqlite(error)) => Some(error),
            _ => None,
        }
    }
}

/// A SQLite error without the SQL text: rusqlite's display of an input
/// error appends the whole remaining input, which for a migration is the
/// rest of its file.
struct Sqlite<'e>(&'e rusqlite::Error);

impl fmt::Display for Sqlite<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            rusqlite::Error::SqlInputError { error, msg, offset, .. } => {
                write!(f, "{msg} ({error}) at offset {offset}")
            }
            error => write!(f, "{error}"),
        }
    }
}

/// A persistence error, its SQLite error displayed as [`Sqlite`] does.
struct Persistence<'e>(&'e PersistenceError);

impl fmt::Display for Persistence<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            PersistenceError::Sqlite(error) => write!(f, "sqlite: {}", Sqlite(error)),
            error => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for InitializeError {}

impl From<rusqlite::Error> for InitializeError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error.into())
    }
}

struct Migration {
    filename: String,
    sql: String,
}

/// Initializes the database at `database` from the migration directory
/// `migrations`, then confirms that the Store admits it.
pub fn initialize(
    database: &Path,
    migrations: &Path,
    creation: Creation,
    installation: Installation,
) -> Result<Initialized, InitializeError> {
    let migrations = read(migrations)?;
    let mut conn = open(database, creation)?;
    let recorded = recorded(&conn)?;
    inventory::require_available(&recorded, &migrations)?;
    let applied = migrate(&mut conn, &migrations, &recorded)?;
    inventory::require_recorded(&self::recorded(&conn)?)?;
    let generation = super::read_generation(&conn).map_err(InitializeError::Generation)?;
    let candidate = establish_candidate(&mut conn, &generation, installation)?;
    super::presets::establish_reference(&mut conn, &generation).map_err(InitializeError::Reference)?;
    conn.close()
        .map_err(|(_, error)| InitializeError::Database(error.into()))?;
    Store::open_expecting(database, &generation)
        .and_then(Store::close)
        .map_err(InitializeError::Admission)?;
    Ok(Initialized { generation, applied, candidate })
}

/// Every `*.sql` file of the directory, in the application's order, with
/// its content, which `readFileSync(..., 'utf8')` decodes with U+FFFD for an
/// ill-formed subsequence.
fn read(dir: &Path) -> Result<Vec<Migration>, InitializeError> {
    let unreadable = |path: &Path, error: std::io::Error| {
        InitializeError::Migrations(format!("{}: {error}", path.display()))
    };
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|error| unreadable(dir, error))? {
        let name = entry.map_err(|error| unreadable(dir, error))?.file_name();
        let Some(name) = name.to_str() else {
            if name.as_encoded_bytes().ends_with(b".sql") {
                return Err(InitializeError::Order(format!("{} is not UTF-8", name.display())));
            }
            continue;
        };
        if name.ends_with(".sql") {
            names.push(name.to_owned());
        }
    }
    let names = order(names)?;
    names
        .into_iter()
        .map(|filename| {
            let path: PathBuf = dir.join(&filename);
            let bytes = std::fs::read(&path).map_err(|error| unreadable(&path, error))?;
            let sql = String::from_utf8_lossy(&bytes).into_owned();
            Ok(Migration { filename, sql })
        })
        .collect()
}

/// One collation element of a filename under ICU's root collation with
/// numeric ordering at base strength, for the characters [`elements`]
/// accepts. Variants are declared in collation order: punctuation, then a
/// digit run of any value, then letters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Element {
    /// Root collation order: space, low line, hyphen-minus, full stop.
    Punctuation(u8),
    /// A digit run by numeric value: its length without leading zeros, then
    /// those digits.
    Number(usize, String),
    /// A letter without case.
    Letter(u8),
}

fn elements(name: &str) -> Option<Vec<Element>> {
    let bytes = name.as_bytes();
    let mut elements = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte.is_ascii_digit() {
            let start = at;
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            let digits = name[start..at].trim_start_matches('0');
            elements.push(Element::Number(digits.len(), digits.to_owned()));
            continue;
        }
        elements.push(match byte {
            b' ' => Element::Punctuation(0),
            b'_' => Element::Punctuation(1),
            b'-' => Element::Punctuation(2),
            b'.' => Element::Punctuation(3),
            b'a'..=b'z' | b'A'..=b'Z' => Element::Letter(byte.to_ascii_lowercase()),
            _ => return None,
        });
        at += 1;
    }
    Some(elements)
}

/// `names` in the order of the application's comparison. That comparison is
/// ICU collation, which is reproduced here only for ASCII letters, digits,
/// space, `_`, `-` and `.`; a filename with any other character is refused
/// rather than ordered by a guess. Two distinct names the comparison holds
/// equal (differing only in letter case or leading zeros) are refused too:
/// the application would apply them in directory-listing order.
fn order(names: Vec<String>) -> Result<Vec<String>, InitializeError> {
    let mut keyed = names
        .into_iter()
        .map(|name| match elements(&name) {
            Some(key) => Ok((key, name)),
            None => Err(InitializeError::Order(format!(
                "{name} has a character outside ASCII letters, digits, space, '_', '-' and '.'"
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(pair) = keyed.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(InitializeError::Order(format!(
            "{} and {} compare equal",
            pair[0].1, pair[1].1
        )));
    }
    Ok(keyed.into_iter().map(|(_, name)| name).collect())
}

/// The comparison of two supported filenames, for the differential
/// qualification of [`order`].
#[cfg(test)]
pub(crate) fn compare(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(elements(a)?.cmp(&elements(b)?))
}

/// Opens (or, where authorized, creates) the database with the
/// application's settings and the native connection settings, and registers
/// the application's SQL functions.
fn open(path: &Path, creation: Creation) -> Result<Connection, InitializeError> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if creation == Creation::Authorized {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(super::BUSY_TIMEOUT)?;
    // The application puts every database it opens in WAL mode, which
    // persists in the file; the Store then requires it.
    let journal: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(InitializeError::Database(PersistenceError::Configuration(format!(
            "journal_mode is {journal}, expected wal"
        ))));
    }
    super::configure(&conn, super::BUSY_TIMEOUT).map_err(InitializeError::Database)?;
    functions::register(&conn)?;
    Ok(conn)
}

/// The filenames `schema_migrations` records, read without creating it;
/// none before it exists.
fn recorded(conn: &Connection) -> Result<HashSet<String>, InitializeError> {
    let mut recorded = HashSet::new();
    let ledger: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'schema_migrations' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    if !ledger {
        return Ok(recorded);
    }
    let mut statement = conn.prepare("SELECT filename FROM schema_migrations")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        // A non-text filename never equals a migration's filename.
        if let ValueRef::Text(name) = row.get_ref(0)? {
            recorded.insert(String::from_utf8_lossy(name).into_owned());
        }
    }
    Ok(recorded)
}

/// Creates the ledger and applies, in order, every migration `recorded`
/// does not name.
fn migrate(
    conn: &mut Connection,
    migrations: &[Migration],
    recorded: &HashSet<String>,
) -> Result<Vec<String>, InitializeError> {
    conn.execute_batch(LEDGER)?;
    let mut applied = Vec::new();
    for migration in migrations {
        if recorded.contains(&migration.filename) {
            continue;
        }
        apply(conn, migration)?;
        applied.push(migration.filename.clone());
    }
    Ok(applied)
}

/// Applies one migration and its marker in one transaction, with foreign
/// keys off outside it (`PRAGMA foreign_keys` cannot change inside a
/// transaction; rebuilding a parent table with them on would cascade into
/// its children), restoring their previous state whatever the outcome.
fn apply(conn: &mut Connection, migration: &Migration) -> Result<(), InitializeError> {
    let prior: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    conn.pragma_update(None, "foreign_keys", false)?;
    let applied = (|| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        execute(&tx, &migration.sql)?;
        tx.execute(MARKER, [&migration.filename])?;
        tx.commit()
    })();
    let restored = conn.pragma_update(None, "foreign_keys", prior != 0);
    applied.map_err(|error| InitializeError::Migration {
        filename: migration.filename.clone(),
        error,
    })?;
    restored?;
    Ok(())
}

/// Runs every statement of `sql` in order, each stepped until it is done,
/// as better-sqlite3's `exec` does (`execute_batch` steps each only once).
fn execute(conn: &Connection, sql: &str) -> rusqlite::Result<()> {
    let mut batch = Batch::new(conn, sql);
    while let Some(mut statement) = batch.next()? {
        let mut rows = statement.raw_query();
        while rows.next()?.is_some() {}
    }
    Ok(())
}

/// Establishes the candidate schema for `generation`.
fn establish_candidate(
    conn: &mut Connection,
    generation: &str,
    installation: Installation,
) -> Result<Candidate, InitializeError> {
    match schema::validate(conn) {
        Ok(Shape::Current) => Ok(Candidate::Current),
        Ok(Shape::Prior | Shape::Identities) => {
            schema::upgrade(conn, generation).map_err(InitializeError::Candidate)?;
            Ok(Candidate::Upgraded)
        }
        Err(PersistenceError::SchemaMissing) if installation == Installation::Authorized => {
            install(conn, generation).map_err(InitializeError::Candidate)
        }
        Err(error) => Err(InitializeError::Candidate(error)),
    }
}

/// Installs the exact candidate schema in one immediate transaction, after
/// confirming inside it that the database is still `generation` and still
/// holds none of the candidate objects; the result must be exactly the
/// current schema or nothing is committed.
fn install(conn: &mut Connection, generation: &str) -> Result<Candidate, PersistenceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::check_generation(&tx, generation)?;
    match schema::validate(&tx) {
        Err(PersistenceError::SchemaMissing) => {}
        Ok(_) => {
            return Err(PersistenceError::SchemaIncompatible(
                "the candidate schema appeared during initialization".to_owned(),
            ));
        }
        Err(error) => return Err(error),
    }
    execute(&tx, schema::EFFECTS_SQL)?;
    if schema::validate(&tx)? != Shape::Current {
        return Err(PersistenceError::SchemaIncompatible(
            "the installation did not produce the current schema".to_owned(),
        ));
    }
    tx.commit()?;
    Ok(Candidate::Installed)
}

#[cfg(test)]
mod tests;
