//! Native effect persistence in the application's existing SQLite database.
//!
//! Only the explicitly invoked initializer ([`initialize`]) runs migrations,
//! creates the database or installs the candidate tables. A Store never
//! does: [`Store::open`] refuses a missing database and a database whose
//! configuration, candidate schema or database generation is not what
//! native writes require.
//!
//! Every write runs in one short `BEGIN IMMEDIATE` transaction that first
//! re-reads the database generation, so a write against a database that has
//! been replaced since the store was opened is refused, never adopted. The
//! generation check does not replace closing the store before a database
//! replacement. A transaction must never be held across filesystem, SMB,
//! codec or IPC work: [`Store::write`] takes a synchronous closure that may
//! only issue the typed statements of [`Write`].
//!
//! **Interruption.** An attempt of the session's write owner
//! ([`Store::attempt_interruptible`]) can be asked to stop while it runs
//! ([`Interruption`]), which happens only once its retirement's drain has
//! ended. The owner records the drain's end in the interruption when the
//! retirement begins ([`Interruption::drain_ends`]), so the attempt itself
//! observes that end, whether or not anyone is waiting for the owner, and
//! the retirement's waiting client may also ask explicitly. The stop is
//! observed in three ways, as none covers every moment alone: before the
//! transaction begins, before its commit and between the items of the
//! substantial loops of [`Write`] ([`Write::check_interrupted`]); by
//! SQLite's progress handler, which the attempt installs on its connection
//! and which stops a statement while it executes, between virtual machine
//! instructions, only while the transaction is open before its commit; and
//! by SQLite's own interruption ([`Store::interrupt_handle`]), which an
//! explicit request also sends and which SQLite discards when it arrives
//! while none of the connection's statements is running. Either way the
//! attempt fails before its commit with [`Failure::Interrupted`] and its
//! transaction is rolled back; an explicit request that reaches the commit
//! itself leaves it classified as every failed commit is ([`Attempted`]).
//! None of them stops operating-system or storage I/O already under way.

pub mod assets;
pub mod books;
pub mod browsing;
pub mod catalogue;
pub mod category;
pub mod conversions;
pub mod covers;
pub mod creation;
pub mod default_categories;
pub mod defaults;
pub mod documents;
pub mod generated;
pub(crate) mod holds;
pub mod identity;
pub mod initialize;
pub mod issuance;
pub mod legacy;
pub mod logs;
pub mod missing;
pub mod notes;
pub(crate) mod notifications;
pub mod obligations;
pub mod options;
pub mod ownership;
pub mod pepper_loss;
pub mod presets;
pub mod projects;
pub mod previews;
pub mod primary_images;
pub mod publications;
pub mod records;
pub mod registration;
pub mod releases;
pub(crate) mod scan;
mod schema;
pub mod settings;
pub mod signatures;
pub mod social_prep;
pub mod tagging;
pub mod transfer;
pub mod watermarks;

use std::ffi::c_int;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, InterruptHandle, OpenFlags, OptionalExtension, TransactionBehavior};

use records::{ItemRecord, OperationId, OperationRecord, Write};

/// The `app_meta` key of the existing database generation, rotated only when
/// a managed Restore adopts another database.
pub(crate) const GENERATION_KEY: &str = "creation_operation_generation";
/// The `app_meta` key of the token that binds this database to the reserved
/// native workspace, which holds the same token in its ownership marker. It
/// is independent of the generation, so it survives a generation rotation
/// and travels with the database file. Beside it Rust writes only the
/// logical database identity ([`identity::IDENTITY_KEY`]), enrolled by the
/// confirmed pepper replacement alone, and the source generations of legacy
/// recovery records ([`legacy::SOURCES_KEY`]), written by the rotation of a
/// managed Restore's stage alone.
pub const WORKSPACE_TOKEN_KEY: &str = "native_workspace_ownership_token";
/// The `app_meta` key of the generated-image publication lifecycle record
/// ([`publications::lifecycle`]), whose mode says that a Restore reset the
/// publications.
pub(crate) const PUBLICATION_LIFECYCLE_KEY: &str = "images.publication_lifecycle.v1";
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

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

impl PersistenceError {
    /// Whether the error is ordinary contention for the database (another
    /// connection held the writer or a lock past the busy timeout), after
    /// which the same transaction may simply be attempted again. Every other
    /// error, such as an I/O, schema, configuration or generation failure or
    /// a refused record, is not established to pass by retrying.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Self::Sqlite(error) if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            )
        )
    }

    /// The infrastructure class of the error (AP-09), from the store's own
    /// error and SQLite's primary and extended result codes. A positive
    /// business refusal is never an error: the attempt returns it as its
    /// typed decision.
    pub fn class(&self) -> Failure {
        use rusqlite::ErrorCode as Code;
        let error = match self {
            Self::Configuration(_) | Self::SchemaMissing | Self::SchemaIncompatible(_) => {
                return Failure::Configuration;
            }
            // A generation marker that is missing or malformed is the whole
            // database's authority, never one operation's.
            Self::GenerationInvalid | Self::GenerationMismatch => return Failure::Generation,
            Self::Conflict(_) => return Failure::Conflict,
            Self::Sqlite(error) => error,
        };
        let extended = match error {
            rusqlite::Error::SqliteFailure(failure, _) => failure.extended_code,
            _ => return Failure::Persistent,
        };
        match error.sqlite_error_code() {
            Some(Code::DatabaseBusy) => Failure::Contention,
            Some(Code::DatabaseLocked) => Failure::Locked,
            Some(Code::SystemIoFailure) => match extended {
                rusqlite::ffi::SQLITE_IOERR_NOMEM => Failure::Capacity,
                rusqlite::ffi::SQLITE_IOERR_SHMOPEN
                | rusqlite::ffi::SQLITE_IOERR_SHMSIZE
                | rusqlite::ffi::SQLITE_IOERR_SHMLOCK
                | rusqlite::ffi::SQLITE_IOERR_SHMMAP => Failure::Wal,
                _ => Failure::Io,
            },
            Some(Code::FileLockingProtocolFailed) => Failure::Wal,
            // A storage that cannot be opened now, such as an unanswered
            // network share, may answer again.
            Some(Code::CannotOpen) => Failure::Io,
            Some(Code::DiskFull | Code::OutOfMemory) => Failure::Capacity,
            Some(Code::OperationInterrupted) => Failure::Interrupted,
            Some(Code::DatabaseCorrupt | Code::NotADatabase) => Failure::Corruption,
            Some(Code::ReadOnly) => match extended {
                // The write-ahead log must be recovered first, which a
                // connection with write access does; it may pass.
                rusqlite::ffi::SQLITE_READONLY_RECOVERY => Failure::Wal,
                // The file the connection opened is no longer the database at
                // its path, as after a replacement: nothing written through
                // this connection could reach the application's database.
                rusqlite::ffi::SQLITE_READONLY_DBMOVED => Failure::Generation,
                // A read-only file, directory, mount or shared-memory file,
                // or a hot journal that cannot be rolled back: configuration
                // that attempting again does not change.
                _ => Failure::ReadOnly,
            },
            _ => Failure::Persistent,
        }
    }
}

/// The infrastructure class of a failed database attempt (AP-09). Only the
/// recoverable classes ([`Failure::recoverable`]) are attempted again, and
/// only for database work that recognizes its own committed effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Another connection holds the database (`SQLITE_BUSY`).
    Contention,
    /// `SQLITE_LOCKED`: a lock within this connection, such as a statement
    /// still active. It is the connection's, never the database's: the
    /// session's write owner closes the connection and attempts the request
    /// again on a reopened one, and the same failure met there is the
    /// request's own (`crate::jobs::writer`).
    Locked,
    /// A storage I/O failure, or storage that cannot be opened now.
    Io,
    /// A failure of the write-ahead log's shared memory or locking protocol.
    Wal,
    /// The disk or memory was exhausted.
    Capacity,
    /// The attempt was interrupted.
    Interrupted,
    /// Other failures that persist, such as a constraint, and statements the
    /// store itself misused: the request's own, not the store's.
    Persistent,
    /// The database's configuration or the native schema is not what native
    /// writes require: no request can be written through the store.
    Configuration,
    /// The database cannot be written (`SQLITE_READONLY` and its extended
    /// codes other than those classified apart): a persistent configuration
    /// failure, never business refusal.
    ReadOnly,
    Corruption,
    /// A typed write found a record in another state than it requires: an
    /// established different outcome is never overwritten.
    Conflict,
    /// The database generation is not the store's, or its marker is missing
    /// or malformed: the store's authority is retired or invalid.
    Generation,
    /// The attempt's own code panicked; its transaction was rolled back.
    Panicked,
}

impl Failure {
    /// Whether attempting again, after a pause and on a reopened connection
    /// where the class calls for one, may succeed.
    pub fn recoverable(self) -> bool {
        matches!(
            self,
            Failure::Contention | Failure::Io | Failure::Wal | Failure::Capacity | Failure::Interrupted
        )
    }

    /// Whether the connection should be closed and opened again before the
    /// next attempt.
    pub fn reopens(self) -> bool {
        matches!(
            self,
            Failure::Io | Failure::Wal | Failure::Capacity | Failure::Interrupted
        )
    }

    /// Whether the failure invalidates the connection's store, session or
    /// generation rather than one operation's records, so that nothing
    /// further may be decided or written through it: a retired or invalid
    /// generation, corruption, a database that cannot be written, a
    /// configuration or schema native writes cannot use, or a connection
    /// whose own state is in the way. Every other class concerns the request
    /// that met it.
    pub fn invalidates_store(self) -> bool {
        self.invalidates_authority() || self == Failure::Locked
    }

    /// Whether the failure invalidates the database authority itself, not
    /// only the connection that met it: a retired or invalid generation,
    /// corruption, a database that cannot be written, or a configuration or
    /// schema native writes cannot use. Reopening does not change any of
    /// them, so nothing is recorded under that authority any more and no
    /// physical call is issued whose outcome would have to be recorded under
    /// it. `SQLITE_LOCKED` invalidates only its connection.
    pub fn invalidates_authority(self) -> bool {
        matches!(
            self,
            Failure::Generation | Failure::Corruption | Failure::ReadOnly | Failure::Configuration
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Failure::Contention => "contention",
            Failure::Locked => "locked",
            Failure::Io => "io",
            Failure::Wal => "wal",
            Failure::Capacity => "capacity",
            Failure::Interrupted => "interrupted",
            Failure::Persistent => "persistent",
            Failure::Configuration => "configuration",
            Failure::ReadOnly => "read_only",
            Failure::Corruption => "corruption",
            Failure::Conflict => "conflict",
            Failure::Generation => "generation",
            Failure::Panicked => "panicked",
        }
    }
}

/// How one transaction attempt of [`Store::attempt`] ended.
#[derive(Debug)]
pub enum Attempted<T> {
    Committed(T),
    /// The transaction did not commit: it failed before its commit, or its
    /// commit failed with the transaction still open (contention, or a
    /// deferred constraint checked at the commit), and a rollback then
    /// succeeded.
    NotCommitted(PersistenceError),
    /// The commit itself failed and nothing establishes that it did not take
    /// effect: only the authoritative records establish whether it did.
    Uncertain(PersistenceError),
}

impl From<rusqlite::Error> for PersistenceError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

/// Whether the write attempt under way is to stop (see "Interruption" in the
/// module documentation): asked explicitly ([`Interruption::request`]), or
/// because the retirement's drain, whose end its owner records once
/// ([`Interruption::drain_ends`]), has ended. Its owner sets the explicit
/// request for each attempt before the attempt begins and only while it may
/// ask that attempt to stop, so a request never reaches another attempt; the
/// drain's end applies to every attempt from then on, as the owner's own
/// rule is.
#[derive(Debug)]
pub struct Interruption(Arc<Stopping>);

#[derive(Debug)]
struct Stopping {
    requested: AtomicBool,
    /// The drain's end as nanoseconds after `origin`, or [`NO_DRAIN`]. An
    /// offset from one fixed instant represents the drain's own instant
    /// exactly in an atomic, so neither the attempt nor SQLite's progress
    /// handler takes a lock to observe it.
    drain: AtomicU64,
    origin: Instant,
    /// Set while an attempt's transaction is open before its commit: only
    /// then may the progress handler stop a statement, so a `COMMIT` or a
    /// `ROLLBACK` is never stopped by it and a commit's outcome is
    /// classified as before.
    armed: AtomicBool,
}

const NO_DRAIN: u64 = u64::MAX;

/// How many SQLite virtual machine instructions run between two checks of
/// the progress handler ([`Store::attempt_interruptible`]): an internal
/// observation granularity, not a limit or a deadline.
pub(crate) const STATEMENT_CHECK_OPS: c_int = 1000;

impl Default for Interruption {
    fn default() -> Interruption {
        Interruption::new()
    }
}

impl Interruption {
    pub fn new() -> Interruption {
        Interruption(Arc::new(Stopping {
            requested: AtomicBool::new(false),
            drain: AtomicU64::new(NO_DRAIN),
            origin: Instant::now(),
            armed: AtomicBool::new(false),
        }))
    }

    /// Sets whether the next or current attempt is asked to stop.
    pub fn set(&self, requested: bool) {
        self.0.requested.store(requested, Ordering::Release);
    }

    pub fn request(&self) {
        self.set(true);
    }

    /// Whether the attempt was asked to stop explicitly.
    pub fn requested(&self) -> bool {
        self.0.requested.load(Ordering::Acquire)
    }

    /// Records the end of the retirement's drain: from that instant on,
    /// every attempt stops, whoever observes it. An earlier end already
    /// recorded stays, as the owner's own drain does.
    pub fn drain_ends(&self, drain: Instant) {
        let offset = u64::try_from(drain.saturating_duration_since(self.0.origin).as_nanos()).unwrap_or(NO_DRAIN - 1);
        self.0.drain.fetch_min(offset, Ordering::AcqRel);
    }

    /// Whether the attempt is to stop now: asked explicitly, or the drain
    /// has ended.
    pub fn stopping(&self) -> bool {
        self.0.stopping()
    }

    /// Arms the progress handler for an open transaction until the guard
    /// is dropped.
    fn arm(&self) -> Armed<'_> {
        self.0.armed.store(true, Ordering::Release);
        Armed(&self.0)
    }
}

impl Stopping {
    fn stopping(&self) -> bool {
        if self.requested.load(Ordering::Acquire) {
            return true;
        }
        let drain = self.drain.load(Ordering::Acquire);
        drain != NO_DRAIN && Instant::now().saturating_duration_since(self.origin) >= Duration::from_nanos(drain)
    }

    /// What SQLite's progress handler answers: stop a statement only of an
    /// armed transaction that is to stop.
    fn stops_statement(&self) -> bool {
        self.armed.load(Ordering::Acquire) && self.stopping()
    }
}

struct Armed<'a>(&'a Stopping);

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        self.0.armed.store(false, Ordering::Release);
    }
}

/// The failure of an attempt that observed its [`Interruption`]: SQLite's
/// own interruption code, so it is classified exactly as a statement SQLite
/// interrupted is ([`Failure::Interrupted`]). It carries no text of its own,
/// so stopping allocates nothing.
pub(crate) fn interrupted() -> PersistenceError {
    PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        None,
    ))
}

/// A stop that its owner sets elsewhere (a read service's retirement, a
/// job's stop), observed by a connection that is not the write owner's and
/// writes nothing, such as a Backup file's: SQLite's progress handler
/// installed on that connection ([`StopSignal::observe`]) stops a statement
/// while it executes, every [`STATEMENT_CHECK_OPS`] instructions, once the
/// stop is set, and the statement then fails with SQLite's own interruption
/// ([`is_interruption`]). It is never set through this handle, so it grants
/// no authority of its own, and as with [`Interruption`] nothing it does
/// stops operating-system or storage I/O already under way.
#[derive(Clone, Debug)]
pub struct StopSignal(Arc<AtomicBool>);

impl StopSignal {
    pub fn new(stop: Arc<AtomicBool>) -> StopSignal {
        StopSignal(stop)
    }

    pub fn stopping(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Installs the progress handler on `conn`; it lives and ends with it.
    pub fn observe(&self, conn: &mut Connection) -> rusqlite::Result<()> {
        let stop = Arc::clone(&self.0);
        conn.progress_handler(STATEMENT_CHECK_OPS, Some(move || stop.load(Ordering::Acquire)))
    }
}

/// Whether `error` is SQLite's own interruption of a statement, as opposed
/// to anything the statement found in its database.
pub fn is_interruption(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::OperationInterrupted)
}

/// The worker's single connection to the application database.
pub struct Store {
    conn: Connection,
    generation: String,
    /// The interruption the connection's progress handler observes, once
    /// installed by an interruptible attempt. The handler lives and ends
    /// with this connection, so a reopened connection installs its own.
    observing: Option<Arc<Stopping>>,
    /// Whether each of the next writes loses its commit's confirmation, in
    /// order (see [`Store::lose_confirmations`]).
    #[cfg(test)]
    lost_confirmations: std::collections::VecDeque<bool>,
    /// The SQLite result code [`Store::make_prompt`] fails with, if set
    /// (see [`Store::refuse_prompt`]).
    #[cfg(test)]
    refused_prompt: Option<i32>,
}

impl Store {
    /// Opens an existing database, applies the native connection settings and
    /// validates the configuration, candidate schema and generation. A
    /// prior-shape schema is accepted as it is, never upgraded: only a
    /// connection opened for its generation upgrades it.
    pub fn open(path: &Path) -> Result<Store, PersistenceError> {
        Ok(Store::open_with(path, BUSY_TIMEOUT)?.0)
    }

    /// Opens the store of the session's write owner (`crate::jobs::writer`)
    /// as [`Store::open_expecting`] does, but with no busy timeout: contention
    /// for the database, from opening and configuration on, is reported at
    /// once ([`PersistenceError::transient`]) instead of waited out inside
    /// the call, and the owner decides when to attempt again while it serves
    /// other requests. Other connections keep their busy timeout.
    pub fn open_writer(path: &Path, generation: &str) -> Result<Store, PersistenceError> {
        let (store, shape) = Store::open_with(path, Duration::ZERO)?;
        store.expecting(generation, shape)
    }

    /// Opens a connection of the session's read service (`crate::reads`)
    /// for `generation`, then makes it read-only (`query_only`), so nothing
    /// read through it can ever write. Read with [`Store::read`], which
    /// confirms the generation each time. It never upgrades the schema: a
    /// prior-shape database is read as it is.
    pub fn open_reader(path: &Path, generation: &str) -> Result<Store, PersistenceError> {
        let (store, _) = Store::open_with(path, BUSY_TIMEOUT)?;
        if store.generation != generation {
            store.close()?;
            return Err(PersistenceError::GenerationMismatch);
        }
        initialize::functions::register_lower(&store.conn)?;
        store.conn.pragma_update(None, "query_only", true)?;
        Ok(store)
    }

    /// The store if it holds `generation`, its prior-shape schema upgraded
    /// first ([`schema::upgrade`]), so only a connection that may write for
    /// the generation ever upgrades it.
    fn expecting(mut self, generation: &str, shape: schema::Shape) -> Result<Store, PersistenceError> {
        if self.generation != generation {
            self.close()?;
            return Err(PersistenceError::GenerationMismatch);
        }
        if shape != schema::Shape::Current {
            schema::upgrade(&mut self.conn, generation)?;
        }
        Ok(self)
    }

    /// Runs `body` inside one deferred read transaction, so everything it
    /// reads is one consistent snapshot, after confirming in that snapshot
    /// that the database is still the store's generation. Nothing `body`
    /// does can commit anything: a read transaction holds no write lock.
    pub fn read<T>(&self, body: impl FnOnce(&Store) -> T) -> Result<T, PersistenceError> {
        let tx = self.conn.unchecked_transaction()?;
        check_generation(&tx, &self.generation)?;
        let value = body(self);
        tx.commit()?;
        Ok(value)
    }

    /// Opens an existing database as [`Store::open`] does, refusing a
    /// symbolic link at the path itself (`SQLITE_OPEN_NOFOLLOW`): the
    /// authoritative writer of `pepper_loss`, which also requires its
    /// descriptor to be the examined file's.
    pub(crate) fn open_unfollowed(path: &Path) -> Result<Store, PersistenceError> {
        Ok(Store::open_flagged(path, BUSY_TIMEOUT, OpenFlags::SQLITE_OPEN_NOFOLLOW)?.0)
    }

    fn open_with(path: &Path, busy_timeout: Duration) -> Result<(Store, schema::Shape), PersistenceError> {
        Store::open_flagged(path, busy_timeout, OpenFlags::empty())
    }

    fn open_flagged(path: &Path, busy_timeout: Duration, extra: OpenFlags) -> Result<(Store, schema::Shape), PersistenceError> {
        // No SQLITE_OPEN_CREATE: a missing database is an error, not a new file.
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra,
        )?;
        configure(&conn, busy_timeout)?;
        let shape = schema::validate(&conn)?;
        let generation = read_generation(&conn)?;
        Ok((
            Store {
                conn,
                generation,
                observing: None,
                #[cfg(test)]
                lost_confirmations: std::collections::VecDeque::new(),
                #[cfg(test)]
                refused_prompt: None,
            },
            shape,
        ))
    }

    /// Opens the database only if it holds `generation`, upgrading a
    /// prior-shape schema. A worker started for one database generation
    /// therefore never writes to the database a Restore has since put at the
    /// same path, however late it opens.
    pub fn open_expecting(path: &Path, generation: &str) -> Result<Store, PersistenceError> {
        let (store, shape) = Store::open_with(path, BUSY_TIMEOUT)?;
        store.expecting(generation, shape)
    }

    /// One integer a test's own statement answers.
    #[cfg(test)]
    pub(crate) fn sum_for_test(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// Reads nothing: whether the database answers a statement.
    pub fn answers(&self) -> Result<(), PersistenceError> {
        Ok(self.conn.query_row("SELECT 1", [], |_| Ok(()))?)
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
        #[cfg(test)]
        let lose = self.lost_confirmations.pop_front() == Some(true);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_generation(&tx, &self.generation)?;
        let write = Write::new(&tx, &self.generation);
        let value = body(&write)?;
        let admitted = write.into_admitted();
        let committed = tx.commit();
        admitted.publish(&self.conn);
        committed?;
        #[cfg(test)]
        if lose {
            return Err(PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("the commit's confirmation was lost".to_owned()),
            )));
        }
        Ok(value)
    }

    /// Runs `body` as [`Store::write`] does, reporting whether a failure
    /// happened before the commit, so that the transaction certainly did not
    /// commit, or at the commit itself, so that it may have.
    pub fn attempt<T>(
        &mut self,
        body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>,
    ) -> Attempted<T> {
        self.attempt_with(None, body)
    }

    /// [`Store::attempt`] that stops once `interruption` is to stop (see
    /// "Interruption" in the module documentation): an attempt to stop
    /// before it begins issues nothing, and one that is to stop while it
    /// runs, in its own code or inside a statement, fails before its commit,
    /// `NotCommitted` with [`Failure::Interrupted`], its transaction rolled
    /// back. A commit already issued is stopped neither by the flag nor by
    /// the progress handler, and its failure is classified as any failed
    /// commit is.
    pub fn attempt_interruptible<T>(
        &mut self,
        interruption: &Interruption,
        body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>,
    ) -> Attempted<T> {
        self.attempt_with(Some(interruption), body)
    }

    /// Installs SQLite's progress handler on this connection for
    /// `interruption`, unless it already observes it: every
    /// [`STATEMENT_CHECK_OPS`] instructions a statement of an armed
    /// transaction stops with SQLite's own interruption once the attempt is
    /// to stop. The handler runs on the thread executing the statement and
    /// only reads atomics.
    fn observe(&mut self, interruption: &Interruption) -> Result<(), PersistenceError> {
        if self.observing.as_ref().is_some_and(|observing| Arc::ptr_eq(observing, &interruption.0)) {
            return Ok(());
        }
        let stopping = Arc::clone(&interruption.0);
        self.conn
            .progress_handler(STATEMENT_CHECK_OPS, Some(move || stopping.stops_statement()))?;
        self.observing = Some(Arc::clone(&interruption.0));
        Ok(())
    }

    /// The handle through which another thread asks SQLite to interrupt the
    /// statement this connection is executing. It names this connection
    /// only: once the store is closed, interrupting through it does nothing.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.conn.get_interrupt_handle()
    }

    fn attempt_with<T>(
        &mut self,
        interruption: Option<&Interruption>,
        body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>,
    ) -> Attempted<T> {
        #[cfg(test)]
        let lose = self.lost_confirmations.pop_front() == Some(true);
        let stopped = || interruption.is_some_and(Interruption::stopping);
        if stopped() {
            return Attempted::NotCommitted(interrupted());
        }
        if let Some(interruption) = interruption
            && let Err(error) = self.observe(interruption)
        {
            return Attempted::NotCommitted(error);
        }
        let tx = match self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
        {
            Ok(tx) => tx,
            Err(error) => return Attempted::NotCommitted(error.into()),
        };
        // Declared after the transaction, so dropped before it: the rollback
        // of an attempt that fails before its commit is never stopped by the
        // progress handler.
        let armed = interruption.map(Interruption::arm);
        if let Err(error) = check_generation(&tx, &self.generation) {
            return Attempted::NotCommitted(error);
        }
        let write = Write::interruptible(&tx, &self.generation, interruption);
        let value = match body(&write) {
            Ok(value) => value,
            Err(error) => return Attempted::NotCommitted(error),
        };
        let admitted = write.into_admitted();
        drop(armed);
        // The transaction is still open, so dropping it rolls it back.
        if stopped() {
            return Attempted::NotCommitted(interrupted());
        }
        // COMMIT is issued on the transaction's own connection, not through
        // `Transaction::commit`, whose drop would roll back before the
        // connection's state could be read. SQLite keeps a transaction open
        // when its COMMIT fails for contention or for a deferred constraint
        // (a deferred foreign key checked only at COMMIT): a ROLLBACK that
        // succeeds then establishes that nothing committed. A failed COMMIT
        // that leaves no transaction open may have been applied, or rolled
        // back automatically (an I/O or capacity failure while committing),
        // so only the authoritative records can tell which.
        if let Err(error) = tx.execute_batch("COMMIT") {
            let error = PersistenceError::from(error);
            if !tx.is_autocommit() {
                return match tx.execute_batch("ROLLBACK") {
                    Ok(()) if tx.is_autocommit() => Attempted::NotCommitted(error),
                    _ => {
                        admitted.publish(&tx);
                        Attempted::Uncertain(error)
                    }
                };
            }
            admitted.publish(&tx);
            return Attempted::Uncertain(error);
        }
        #[cfg(test)]
        scan::timed::committed();
        admitted.publish(&tx);
        drop(tx);
        #[cfg(test)]
        if lose {
            return Attempted::Uncertain(PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                Some("the commit's confirmation was lost".to_owned()),
            )));
        }
        Attempted::Committed(value)
    }

    /// Makes the connection report contention at once, from its next
    /// statement on, instead of waiting out a busy timeout: the session's
    /// write owner configures every store it accepts this way, whether it
    /// opened the store itself or was handed one already open.
    pub fn make_prompt(&self) -> Result<(), PersistenceError> {
        #[cfg(test)]
        if let Some(code) = self.refused_prompt {
            return Err(PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                Some("injected prompt refusal".to_owned()),
            )));
        }
        self.conn.busy_timeout(Duration::ZERO)?;
        Ok(())
    }

    /// The database file the store was opened on, for reopening it; `None`
    /// for a database without a file.
    pub fn path(&self) -> Option<std::path::PathBuf> {
        self.conn
            .path()
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
    }

    /// Runs `sql` on this store's own connection, such as a temporary
    /// trigger, which no other connection sees and no schema records.
    #[cfg(test)]
    pub(crate) fn run_on_connection(&self, sql: &str) {
        self.conn.execute_batch(sql).unwrap();
    }

    /// The connection's busy timeout as SQLite reports it, in milliseconds.
    #[cfg(test)]
    pub(crate) fn busy_timeout_ms(&self) -> i64 {
        self.conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap()
    }

    /// Makes each of the next writes whose entry in `pattern` is true commit
    /// and then report contention, as a commit whose confirmation is lost
    /// does: its caller cannot tell it committed. A write that fails before
    /// its commit consumes its entry too.
    #[cfg(test)]
    pub(crate) fn lose_confirmations(&mut self, pattern: &[bool]) {
        self.lost_confirmations = pattern.iter().copied().collect();
    }

    /// Makes [`Store::make_prompt`] fail with the SQLite result `code`, as a
    /// handed-over store that cannot be configured does.
    #[cfg(test)]
    pub(crate) fn refuse_prompt(&mut self, code: i32) {
        self.refused_prompt = Some(code);
    }

    /// Leaves a prepared statement unfinalized, so the connection's close
    /// fails, as SQLite reports a close it cannot complete.
    #[cfg(test)]
    pub(crate) fn obstruct_close(&self) {
        std::mem::forget(self.conn.prepare("SELECT 1").unwrap());
    }

    /// Shortens the busy timeout, so a test of contention waits less.
    #[cfg(test)]
    pub(crate) fn set_busy_timeout(&self, timeout: Duration) {
        self.conn.busy_timeout(timeout).unwrap();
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

    /// A bounded batch of the unsettled operations of one recorded scope
    /// ([`records::read_unsettled_batch`]).
    pub fn unsettled_batch(
        &self,
        project_id: Option<i64>,
        root_label: &str,
        from: Option<(i64, &OperationId)>,
        including: bool,
        limit: u32,
    ) -> Result<Vec<OperationRecord>, PersistenceError> {
        records::read_unsettled_batch(&self.conn, project_id, root_label, from, including, limit)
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

fn configure(conn: &Connection, busy_timeout: Duration) -> Result<(), PersistenceError> {
    conn.busy_timeout(busy_timeout)?;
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

/// Confirms that the database holds the generation `expected`, as
/// [`read_generation`] reads it, comparing the stored value where SQLite
/// holds it: every transaction checks this before anything else, after a
/// physical effect too, so the check copies nothing out of the row.
fn check_generation(conn: &Connection, expected: &str) -> Result<(), PersistenceError> {
    let found = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            [GENERATION_KEY],
            |row| {
                Ok(match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Text(value) => match std::str::from_utf8(value) {
                        Ok(value) if !records::is_hex128(value) => None,
                        Ok(value) => Some(value == expected),
                        Err(_) => None,
                    },
                    _ => None,
                })
            },
        )
        .optional()?;
    match found {
        Some(Some(true)) => Ok(()),
        Some(Some(false)) => Err(PersistenceError::GenerationMismatch),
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

/// The storage class `typeof()` names.
pub(crate) fn storage_class(named: rusqlite::types::ValueRef<'_>) -> rusqlite::types::Type {
    use rusqlite::types::{Type, ValueRef};
    match named {
        ValueRef::Text(b"integer") => Type::Integer,
        ValueRef::Text(b"real") => Type::Real,
        ValueRef::Text(b"text") => Type::Text,
        ValueRef::Text(b"blob") => Type::Blob,
        _ => Type::Null,
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
pub(crate) mod tests;
