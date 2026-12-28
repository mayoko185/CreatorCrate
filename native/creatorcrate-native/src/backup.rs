//! Native managed application database Backup (DBF-L4-WP3; L4-WP3-D01): the
//! permanent owner of the application database snapshots in the managed
//! Backup directory (`APP_DATA_ROOT/backups`), their creation, validation,
//! listing, deletion, retention and publication. Creation, deletion and
//! explicit verification ([`verification`]) are one gated continuation job
//! kind, [`KIND`], whose typed specification names the operation; listing and
//! inspection are records-only reads of the session's read service
//! ([`READS`]).
//!
//! **Snapshot.** A creation opens its own source connection to the live
//! database and its own destination connection to a new file in a private
//! staging directory, and copies the database with SQLite's online Backup
//! API in bounded steps ([`PAGES_PER_STEP`] pages per continuation step,
//! yielding between steps). The source holds one deferred read transaction
//! from before the first step until the last, so every step copies the same
//! committed snapshot, committed WAL content included, and no write of
//! another connection restarts the copy. That read transaction takes no
//! write lock: the session's write owner, its readers, other jobs and other
//! Backups go on committing and reading while it is open, and only WAL
//! checkpointing cannot pass the snapshot until it ends. Neither the write
//! owner nor any connection of the read service is used. The source confirms
//! in its snapshot that the database is the composition's generation.
//!
//! **Publication.** The completed destination is closed, reopened once to
//! convert it to a standalone rollback-journal (DELETE) file, its owned
//! sidecars are removed, and it is validated completely, as an explicit
//! verification and a Restore do ([`check`]): first it waits, holding no worker, for its staged validation
//! eligibility ([`eligibility`], L4-WP3-D03), so concurrent validations
//! never occupy every execution slot, and gives that back once the check has
//! ended. It is also checked to carry the source snapshot's creation
//! generation and logical identity unchanged (D11.6: nothing is enrolled,
//! regenerated or rotated). Only then is it synchronized and published with
//! one no-replace rename to `creatorcrate-<UTC timestamp>.sqlite`, or the
//! first free numeric suffix (`-1`, `-2`, ...), so a publication never
//! overwrites anything. A snapshot that failed or was not validated is never
//! published, and its staging directory, the only thing it created, is
//! removed. Confirmed publication followed by a directory synchronization,
//! cleanup or retention failure is reported as published with that warning.
//!
//! **Retention.** After a confirmed publication, the managed Backups beyond
//! the newest `retention` (the deployment's `BACKUP_RETENTION_COUNT`, read by
//! the host) are deleted oldest first, never the one just published; zero
//! retention disables pruning. A pruning failure is a warning of a published
//! Backup, never a failure of it.
//!
//! **Listing and deletion.** Only names of the managed shape that are
//! regular files, not symbolic links and not the live database (by device
//! and inode, so a database path inside the Backup directory is protected)
//! are listed, ordered newest first as the application always ordered them
//! (modification time, then numeric suffix, then name). A listing is
//! delivered in bounded pages (at most [`PAGE_LIMIT`] entries) before or
//! after a keyset cursor, with the counts of the Backups on either side, so
//! nothing is silently truncated, every Backup stays reachable, and a page
//! holds at most one entry more than its limit however many Backups exist
//! (L4-WP3-D04). The same one pass counts every Backup by what is known of
//! its validity. One selected Backup is inspected without listing any other. A
//! deletion removes exactly the selected managed file after the same checks.
//!
//! **Validity.** Only a complete validation ([`check`]) establishes whether a
//! Backup is valid, and its cost grows with the Backup, so no read performs
//! one: listing and inspecting open no Backup and report what the session's
//! observations hold ([`observation`]), a Backup nobody verified in this
//! session, or that changed since, being `unverified`. A verification runs
//! only where a client asks for it. What was observed says nothing about
//! corruption since then, and nothing that must not act on a corrupted Backup
//! consults it: a Restore always validates its own copy completely.
//!
//! **Coordination.** Only actual name conflicts are coordinated: every
//! publication rename and every deletion or pruning unlink, each a single
//! short call, is made under the authority's one name lock, so no deletion
//! can remove a name a concurrent publication has just taken. Nothing is held
//! across a snapshot, a validation or a wait, so creations, listings,
//! verifications and deletions run concurrently.
//!
//! **Lifecycle.** Every connection this job opens is owned by its
//! continuation and closed when its operation ends; a stop or the session's
//! retirement ends a creation at its next step, closing both connections and
//! removing its staging directory before the job ends, so the engine's
//! retirement settles it like any other continuation. A stop never interrupts
//! a publication rename or a deletion already begun. A read opens nothing but
//! the managed directory; the read service's retirement waits for the read
//! being served, as for every read, within the session's one retirement
//! deadline.
//!
//! **Accounting.** The job's structure capacity ([`Backing::structure_bytes`])
//! covers what its continuation, outcome, names and paths hold at their
//! largest. A read holds the read service's own reservation of one read and
//! its maximal result, which bounds its page. The observations hold a standing
//! reservation of their one fixed allocation. The SQLite connections' own
//! memory (page caches) follows the provisional SQLite accounting of every
//! native connection; concurrent Backup jobs are bounded by the engine's
//! continuation capacity and reads by the read capacity.

mod observation;
#[cfg(test)]
mod tests;
mod verification;

use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::raw::c_int;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, ffi};
use serde_json::{Value, json};

use crate::jobs::{
    Bound, Class, Completion, Continuation, Declared, Execution, Identity, Need, Next, Reservation, Resource, Retained, SpecificationAuthority, Wait,
};
use crate::persistence::StopSignal;
use crate::recovery::job::Composition;
use crate::specification::json::{self as spec, Node};
use observation::{FileIdentity, ObservationTable, Observed, Status, errors_of};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "database_backup";
/// The engine grant every Backup job is submitted under. The job is phased,
/// so the grant excludes nothing.
pub const GRANT: &str = "database-backup";
/// The managed Backup directory beneath the installation root.
pub const DIRECTORY: &str = "backups";
const PREFIX: &str = "creatorcrate-";
const EXTENSION: &str = ".sqlite";
/// A private staging directory's name: never of the managed shape, so it is
/// never listed, selected or pruned.
const STAGING_PREFIX: &str = ".creatorcrate-backup-";
const SNAPSHOT: &str = "snapshot.sqlite";
/// The application's required first migration: every supported history
/// records it.
const INITIAL_MIGRATION: &str = "001_initial.sql";
/// The creation generation and logical identity keys of `app_meta`.
const IDENTITY_KEYS: [&str; 2] = [crate::persistence::GENERATION_KEY, crate::persistence::identity::IDENTITY_KEY];

/// Pages one creation step copies: one bounded step between two yields.
pub const PAGES_PER_STEP: c_int = 256;
/// Directory entries one listing or retention step examines.
pub const ENTRIES_PER_STEP: usize = 256;
/// The most entries one listing delivers: its result stays far within one
/// protocol frame (64 KiB) at the longest entry.
pub const PAGE_LIMIT: usize = 100;
/// The longest directory entry name (Linux `NAME_MAX`).
const MAX_NAME_BYTES: usize = 255;
const MAX_DETAIL_BYTES: usize = 512;
/// Numeric suffixes a publication tries before it gives up.
const MAX_SUFFIXES: u32 = 10_000;
/// Attempts at a fresh private staging name.
const STAGING_ATTEMPTS: usize = 8;
/// What one open directory stream holds (glibc's `DIR` buffer is 32 KiB, or
/// the directory's block size if larger), with a margin.
const DIRECTORY_STREAM_BYTES: u64 = 64 << 10;

/// The validation messages, as the application has always worded them.
pub mod message {
    pub const MISSING: &str = "Backup file does not exist.";
    pub const SYMLINK: &str = "Backup file is a symbolic link.";
    pub const NOT_FILE: &str = "Backup path is not a regular file.";
    pub const EMPTY: &str = "Backup file is empty.";
    pub const UNOPENABLE: &str = "Backup file could not be opened as a SQLite database.";
    pub const INTEGRITY: &str = "Backup failed the SQLite integrity check.";
    pub const NO_LEDGER: &str = "Backup is missing the CreatorCrate schema migration table.";
    pub const NO_MARKER: &str = "Backup is missing required CreatorCrate schema markers.";
    pub const NEWER: &str = "Backup schema is newer than this application version supports.";
    pub const UNVALIDATED: &str = "Backup database could not be validated.";
}

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 { 0 } else { bytes as u64 + crate::specification::ALLOCATION_OVERHEAD }
}

/// The managed Backup authority the connected composition grants
/// ([`Composition::with_backups`]): the managed directory, the live database
/// it protects and the retention it applies, the one lock of name mutations,
/// and the session's observations of the Backups' validity.
pub struct Managed {
    directory: PathBuf,
    database: PathBuf,
    retention: u64,
    names: Mutex<()>,
    /// Taken after `names` where both are, and never held across I/O.
    observations: Mutex<Option<Box<ObservationTable>>>,
    #[cfg(test)]
    pub(crate) hold: Hold,
}

/// Deterministic test control of the jobs over one authority: the next
/// `armed` creations stop between two copy steps (their snapshot begun)
/// until `released`, counting each held step in `held`; a pruning of
/// `fail_removal` fails; a listing with `listing` armed is held after its
/// first scan step, which it reports, until released (taken once).
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Hold {
    pub(crate) armed: std::sync::atomic::AtomicUsize,
    pub(crate) released: std::sync::atomic::AtomicBool,
    pub(crate) held: std::sync::atomic::AtomicUsize,
    pub(crate) fail_removal: Mutex<Option<String>>,
    pub(crate) listing: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Creations whose copy completed, each then waiting for its staged
    /// validation eligibility.
    pub(crate) copied: std::sync::atomic::AtomicUsize,
    /// Staging directories in the order their copies completed, and in the
    /// order their staged validations began.
    pub(crate) copied_order: Mutex<Vec<PathBuf>>,
    pub(crate) validated_order: Mutex<Vec<PathBuf>>,
    /// Applied once, to the staged snapshot of the next validation granted
    /// its eligibility, just before its integrity check, so that a test can
    /// make that check or the carried identity comparison fail (taken once).
    pub(crate) staged: Mutex<Option<Box<dyn FnOnce(&Path) + Send>>>,
    /// The most entries a listing page held at once.
    pub(crate) listing_peak: std::sync::atomic::AtomicUsize,
    /// Explicit verifications that began to wait for their eligibility.
    pub(crate) verifications_waited: std::sync::atomic::AtomicUsize,
    /// The name of a Backup whose storage establishes no identity.
    pub(crate) unidentified: Mutex<Option<String>>,
}

#[cfg(test)]
impl Hold {
    /// Called before scan step `step` (from 0) of a listing.
    fn listing_step(&self, step: usize) {
        if step == 1
            && let Some((reached, release)) = self.listing.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            let _ = reached.send(());
            let _ = release.recv();
        }
    }
}

impl fmt::Debug for Managed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Managed")
            .field("directory", &self.directory)
            .field("database", &self.database)
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl Managed {
    /// The managed directory `installation/backups` of the live `database`,
    /// keeping the newest `retention` Backups after each publication (zero
    /// keeps all).
    pub fn new(installation: &Path, database: &Path, retention: u64) -> Managed {
        Managed {
            directory: installation.join(DIRECTORY),
            database: database.to_owned(),
            retention,
            names: Mutex::new(()),
            observations: Mutex::new(None),
            #[cfg(test)]
            hold: Hold::default(),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The managed directory as it is: `Ok(false)` when absent, refused when
    /// it is a symbolic link or not a directory. With `create`, an absent
    /// directory is created (owner-only), as the application always did.
    fn ready(&self, create: bool) -> io::Result<bool> {
        match fs::symlink_metadata(&self.directory) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::other("the Backup directory is a symbolic link")),
            Ok(metadata) if !metadata.is_dir() => Err(io::Error::other("the Backup directory path is not a directory")),
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                match fs::DirBuilder::new().mode(0o700).create(&self.directory) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.ready(false),
                    Err(e) => Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The device and inode of the live database, followed and not, as far
    /// as they can be read now: a managed entry with either identity is the
    /// live database and never listed, deleted or pruned.
    fn live(&self) -> Live {
        let identity = |metadata: io::Result<fs::Metadata>| metadata.ok().map(|m| (m.dev(), m.ino()));
        Live([identity(fs::metadata(&self.database)), identity(fs::symlink_metadata(&self.database))])
    }

    /// Whether `metadata` is the live database's (a Restore never selects it).
    pub(crate) fn is_live(&self, metadata: &fs::Metadata) -> bool {
        self.live().is(metadata)
    }
}

#[derive(Clone, Copy, Debug)]
struct Live([Option<(u64, u64)>; 2]);

impl Live {
    fn is(&self, metadata: &fs::Metadata) -> bool {
        self.0.contains(&Some((metadata.dev(), metadata.ino())))
    }
}

/// The numeric suffix of a managed name, if it is one: `""` for none.
fn managed(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(PREFIX)?.strip_suffix(EXTENSION)?;
    let bytes = rest.as_bytes();
    // YYYY-MM-DDTHHMMSSZ
    let shape = b"dddd-dd-ddTddddddZ";
    if bytes.len() < shape.len() {
        return None;
    }
    for (byte, expected) in bytes.iter().zip(shape) {
        let fits = if *expected == b'd' { byte.is_ascii_digit() } else { byte == expected };
        if !fits {
            return None;
        }
    }
    let suffix = &rest[shape.len()..];
    if suffix.is_empty() {
        return Some("");
    }
    let digits = suffix.strip_prefix('-')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

/// Whether `name` is a managed Backup filename (`creatorcrate-<timestamp>
/// [-<n>].sqlite`).
pub fn is_managed(name: &str) -> bool {
    managed(name).is_some()
}

/// A managed entry's order: newer compares greater. Modification time
/// first, then the numeric suffix (a later collision is newer), then the
/// name: the application's own order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub modified_ms: i64,
    pub name: String,
}

impl Key {
    fn suffix(&self) -> &str {
        let digits = managed(&self.name).unwrap_or("");
        digits.trim_start_matches('0')
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Key) -> Ordering {
        let (a, b) = (self.suffix(), other.suffix());
        self.modified_ms
            .cmp(&other.modified_ms)
            .then_with(|| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
            .then_with(|| self.name.as_bytes().cmp(other.name.as_bytes()))
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Key) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// ECMAScript `Math.round`.
fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// A file's modification time in milliseconds as the application presents
/// it (`fs.statSync(path).mtime`): `Math.round(seconds * 1000 + nanoseconds /
/// 1e6)` in double precision (see `persistence::generated::modified_at`).
fn modified_ms(metadata: &fs::Metadata) -> i64 {
    modified_millis(metadata.mtime(), metadata.mtime_nsec())
}

/// [`modified_ms`] of a time as the storage reports it.
pub(crate) fn modified_millis(seconds: i64, nanoseconds: i64) -> i64 {
    js_round(seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6) as i64
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// The managed name of a Backup published at `ms`: `creatorcrate-YYYY-MM-
/// DDTHHMMSSZ.sqlite`, then `-<suffix>` before the extension when `suffix`
/// is not zero.
fn published_name(ms: i64, suffix: u32) -> Option<String> {
    let iso = crate::authentication::service::iso_timestamp(ms)?;
    // YYYY-MM-DDTHH:MM:SS.sssZ
    let (date, time) = iso.split_once('T')?;
    let time: String = time.get(..8)?.chars().filter(|c| *c != ':').collect();
    let suffix = if suffix == 0 { String::new() } else { format!("-{suffix}") };
    let name = format!("{PREFIX}{date}T{time}Z{suffix}{EXTENSION}");
    is_managed(&name).then_some(name)
}

/// `text` within [`MAX_DETAIL_BYTES`], cut at a character boundary.
fn bounded(text: impl fmt::Display) -> String {
    let mut detail = text.to_string();
    if detail.len() > MAX_DETAIL_BYTES {
        let mut end = MAX_DETAIL_BYTES - 3;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        detail.truncate(end);
        detail.push_str("...");
    }
    detail.shrink_to(MAX_DETAIL_BYTES);
    detail
}

/// The validity of one Backup file and why it is invalid.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Validity {
    pub errors: Vec<&'static str>,
}

impl Validity {
    pub fn valid(&self) -> bool {
        self.errors.is_empty()
    }

    fn invalid(error: &'static str) -> Validity {
        Validity { errors: vec![error] }
    }
}

/// `path` as a read-only, immutable SQLite URI: the file is opened as it
/// is, never created, never locked and never given sidecars, so validating a
/// Backup changes nothing in the managed directory.
fn immutable_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// Opens an existing Backup file for reading only (never created, never a
/// symbolic link at its last component, immutable).
fn open_backup(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        immutable_uri(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

/// What validating a Backup file established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Validation {
    /// Validated: valid, or invalid with its errors.
    Checked(Validity),
    /// Its stop was observed before or while it ran: nothing is established
    /// about the file, which is reported neither valid nor invalid.
    Interrupted,
}

/// A validation and whether the connection it opened, if any, closed
/// without failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validated {
    pub validation: Validation,
    pub closed: bool,
}

impl Validated {
    fn checked(validity: Validity) -> Validated {
        Validated { validation: Validation::Checked(validity), closed: true }
    }
}

/// [`check`] that nothing stops: only tests, which compare validities.
#[cfg(test)]
pub fn validate(path: &Path) -> Validity {
    match check(path, &StopSignal::new(Arc::new(std::sync::atomic::AtomicBool::new(false)))).validation {
        Validation::Checked(validity) => validity,
        Validation::Interrupted => unreachable!("nothing stops it"),
    }
}

/// Validates the existing Backup file at `path` without changing it: a
/// contained regular file (not a symbolic link) that is not empty, opens as
/// a SQLite database, passes `PRAGMA integrity_check`, records the initial
/// migration and records no migration this application does not ship (an
/// older history is supported; a newer one is refused). Opening is never
/// taken as validity, and nothing is initialized, migrated or repaired.
///
/// `stop` (its job's stop) is observed before the file is opened and, through SQLite's progress
/// handler on its connection, while its statements run: SQLite's own
/// interruption then ends the check as [`Validation::Interrupted`], never as
/// an error of the file. Its connection is closed before this returns.
pub fn check(path: &Path, stop: &StopSignal) -> Validated {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return Validated::checked(Validity::invalid(message::MISSING)),
    };
    if metadata.file_type().is_symlink() {
        return Validated::checked(Validity::invalid(message::SYMLINK));
    }
    if !metadata.is_file() {
        return Validated::checked(Validity::invalid(message::NOT_FILE));
    }
    if metadata.len() == 0 {
        return Validated::checked(Validity::invalid(message::EMPTY));
    }
    if stop.stopping() {
        return Validated { validation: Validation::Interrupted, closed: true };
    }
    let Ok(mut conn) = open_backup(path) else {
        return Validated::checked(Validity::invalid(message::UNOPENABLE));
    };
    #[cfg(test)]
    let phase = Arc::new(std::sync::atomic::AtomicU8::new(0));
    #[cfg(test)]
    let observed = held::observe(&mut conn, path, stop, &phase);
    #[cfg(not(test))]
    let observed = stop.observe(&mut conn);
    let mut errors = Vec::new();
    let checked = observed.and_then(|()| -> rusqlite::Result<()> {
        #[cfg(test)]
        phase.store(1, std::sync::atomic::Ordering::SeqCst);
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        #[cfg(test)]
        phase.store(2, std::sync::atomic::Ordering::SeqCst);
        if integrity != "ok" {
            errors.push(message::INTEGRITY);
        }
        // The ledger as the native initializer finds it: by name in any case.
        let ledger: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations' COLLATE NOCASE",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if ledger.is_none() {
            errors.push(message::NO_LEDGER);
            return Ok(());
        }
        let mut statement = conn.prepare("SELECT filename FROM schema_migrations")?;
        let mut rows = statement.query([])?;
        let (mut initial, mut newer) = (false, false);
        while let Some(row) = rows.next()? {
            let filename: Option<String> = row.get(0).ok();
            match filename.as_deref() {
                Some(INITIAL_MIGRATION) => initial = true,
                Some(name) if crate::persistence::initialize::inventory::REQUIRED.contains(&name) => {}
                _ => newer = true,
            }
        }
        if !initial {
            errors.push(message::NO_MARKER);
        }
        if newer {
            errors.push(message::NEWER);
        }
        Ok(())
    });
    let closed = conn.close().is_ok();
    let validation = match checked {
        Ok(()) => Validation::Checked(Validity { errors }),
        Err(e) if crate::persistence::is_interruption(&e) => Validation::Interrupted,
        Err(_) => {
            errors.push(message::UNVALIDATED);
            Validation::Checked(Validity { errors })
        }
    };
    Validated { validation, closed }
}

/// Deterministic test control of validations: [`HOLDS`] holds the
/// integrity check of a file under a directory at one of its progress
/// observations until released, the test retiring or stopping meanwhile.
#[cfg(test)]
pub(crate) mod held {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::SeqCst};
    use std::sync::{Arc, Mutex, PoisonError, mpsc};

    use rusqlite::Connection;

    use crate::persistence::{STATEMENT_CHECK_OPS, StopSignal};

    /// Holds the check at observation `at` until `release` is sent or
    /// dropped, or its stop is set, whichever is first (at most a minute).
    pub(crate) struct Hold {
        pub(crate) directory: PathBuf,
        /// The progress observation inside the integrity check, from 1, at
        /// which it is held; `u64::MAX` only counts.
        pub(crate) at: u64,
        /// Observations inside the integrity check so far.
        pub(crate) observed: Arc<AtomicU64>,
        /// Set once the handler answered that the check is to stop.
        pub(crate) stopped: Arc<std::sync::atomic::AtomicBool>,
        /// Sent once held.
        pub(crate) reached: mpsc::Sender<()>,
        pub(crate) release: mpsc::Receiver<()>,
    }

    impl Hold {
        pub(crate) fn new(directory: &Path, at: u64) -> (Hold, mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (reached, held) = mpsc::channel();
            let (release_tx, release) = mpsc::channel();
            let hold = Hold { directory: directory.to_owned(), at, observed: Arc::default(), stopped: Arc::default(), reached, release };
            (hold, held, release_tx)
        }

        pub(crate) fn arm(self) {
            HOLDS.lock().unwrap_or_else(PoisonError::into_inner).push(self);
        }
    }

    pub(crate) static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    /// A valid managed Backup `name` in `directory` (created if absent)
    /// whose integrity check passes many progress observations: small
    /// pages, many rows and an index, every shipped migration recorded.
    pub(crate) fn large_backup(directory: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA page_size = 512;
             PRAGMA journal_mode = DELETE;
             CREATE TABLE schema_migrations (filename TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE backup_test_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             CREATE INDEX backup_test_rows_label ON backup_test_rows (label);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
                 INSERT INTO backup_test_rows (id, label) SELECT i, hex(randomblob(16)) FROM n;",
        )
        .unwrap();
        for migration in crate::persistence::initialize::inventory::REQUIRED {
            conn.execute("INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, 'then')", [migration]).unwrap();
        }
        conn.close().unwrap();
        path
    }

    /// Installs the progress handler of `stop` on `conn`, wrapped by the
    /// hold of `path`'s directory, if one is armed (taken once).
    pub(super) fn observe(conn: &mut Connection, path: &Path, stop: &StopSignal, phase: &Arc<AtomicU8>) -> rusqlite::Result<()> {
        let hold = {
            let mut holds = HOLDS.lock().unwrap_or_else(PoisonError::into_inner);
            holds.iter().position(|hold| path.starts_with(&hold.directory)).map(|at| holds.remove(at))
        };
        let Some(hold) = hold else {
            return stop.observe(conn);
        };
        let (stop, phase) = (stop.clone(), Arc::clone(phase));
        conn.progress_handler(
            STATEMENT_CHECK_OPS,
            Some(move || {
                if phase.load(SeqCst) == 1 && hold.observed.fetch_add(1, SeqCst) + 1 == hold.at {
                    let _ = hold.reached.send(());
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                    while !stop.stopping() && std::time::Instant::now() < until {
                        match hold.release.recv_timeout(std::time::Duration::from_millis(2)) {
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            _ => break,
                        }
                    }
                }
                let stopping = stop.stopping();
                if stopping {
                    hold.stopped.store(true, SeqCst);
                }
                stopping
            }),
        )
    }
}

/// The creation generation and logical identity texts of a database's
/// `app_meta`, as stored (absent ones `None`).
fn identity_of(conn: &Connection) -> rusqlite::Result<[Option<String>; 2]> {
    let read = |key: &str| {
        conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| row.get::<_, Option<String>>(0))
            .optional()
            .map(Option::flatten)
    };
    Ok([read(IDENTITY_KEYS[0])?, read(IDENTITY_KEYS[1])?])
}

/// SQLite's online Backup of one source snapshot into one destination, held
/// across continuation steps. It owns both connections and the backup
/// object, and finishes the backup before either connection closes.
///
/// rusqlite's safe `backup::Backup` borrows both connections for its whole
/// life, so it cannot be kept in a continuation between two steps; this uses
/// the same SQLite C API (`sqlite3_backup_init`, `_step`, `_remaining`,
/// `_pagecount`, `_finish`) through rusqlite's own `ffi`.
struct Online {
    handle: Option<NonNull<ffi::sqlite3_backup>>,
    destination: Option<Connection>,
    source: Option<Connection>,
}

// SAFETY: the backup object is used only through `&mut self` or by value, so
// one thread at a time, together with the two connections it was created
// for, which move with it (a `Connection` is `Send`); SQLite is built
// threadsafe and the connections are opened without shared state.
unsafe impl Send for Online {}

/// How one step of an [`Online`] backup ended.
#[derive(Debug, PartialEq, Eq)]
enum Stepped {
    More,
    Done,
}

fn sqlite_message(conn: &Connection) -> String {
    // SAFETY: the handle is the open connection's; `sqlite3_errmsg` returns
    // a NUL-terminated string valid until the next call on it, copied here.
    unsafe {
        let text = ffi::sqlite3_errmsg(conn.handle());
        if text.is_null() {
            return "unknown SQLite error".to_owned();
        }
        std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned()
    }
}

impl Online {
    /// Begins copying the `main` database of `source` into that of
    /// `destination`. `source` must already hold the read transaction of the
    /// snapshot to copy, and `destination` none.
    fn begin(source: Connection, destination: Connection) -> Result<Online, String> {
        let main = c"main";
        // SAFETY: both handles are open connections owned here; the names
        // are NUL-terminated; a null result leaves no backup object.
        let handle = unsafe { ffi::sqlite3_backup_init(destination.handle(), main.as_ptr(), source.handle(), main.as_ptr()) };
        match NonNull::new(handle) {
            Some(handle) => Ok(Online { handle: Some(handle), destination: Some(destination), source: Some(source) }),
            None => Err(format!("the online Backup could not begin: {}", sqlite_message(&destination))),
        }
    }

    fn step(&mut self, pages: c_int) -> Result<Stepped, String> {
        let Some(handle) = self.handle else {
            return Err("the online Backup has ended".to_owned());
        };
        // SAFETY: the handle is live until `finish`.
        let rc = unsafe { ffi::sqlite3_backup_step(handle.as_ptr(), pages) };
        match rc {
            ffi::SQLITE_OK => Ok(Stepped::More),
            ffi::SQLITE_DONE => Ok(Stepped::Done),
            rc => Err(format!("an online Backup step failed (SQLite result {rc}): {}", ffi::code_to_str(rc))),
        }
    }

    /// The pages copied and the source's pages, as of the last step.
    fn progress(&self) -> (u64, u64) {
        let Some(handle) = self.handle else {
            return (0, 0);
        };
        // SAFETY: the handle is live until `finish`.
        let (remaining, total) = unsafe { (ffi::sqlite3_backup_remaining(handle.as_ptr()), ffi::sqlite3_backup_pagecount(handle.as_ptr())) };
        let total = u64::try_from(total).unwrap_or(0);
        (total.saturating_sub(u64::try_from(remaining).unwrap_or(0)), total)
    }

    /// Finishes the backup and hands back both connections; `Err` if the
    /// backup failed (the connections are then closed on drop).
    fn finish(mut self) -> Result<(Connection, Connection), String> {
        let rc = self.release();
        let (source, destination) = (self.source.take(), self.destination.take());
        match (rc, source, destination) {
            (ffi::SQLITE_OK, Some(source), Some(destination)) => Ok((source, destination)),
            (rc, _, _) => Err(format!("the online Backup did not finish (SQLite result {rc}): {}", ffi::code_to_str(rc))),
        }
    }

    fn release(&mut self) -> c_int {
        match self.handle.take() {
            // SAFETY: the handle is finished exactly once, before either
            // connection can close.
            Some(handle) => unsafe { ffi::sqlite3_backup_finish(handle.as_ptr()) },
            None => ffi::SQLITE_OK,
        }
    }
}

impl Drop for Online {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn text(node: Option<Node<'_>>, name: &str) -> Result<String, String> {
    node.filter(Node::is_string)
        .and_then(|node| node.string())
        .ok_or_else(|| format!("\"{name}\" must be a string"))
}

/// One operation of a Backup job that changes the managed directory,
/// validated from its specification. Every operation of the kind, an explicit
/// verification ([`verification`]) included, is a CSRF-protected job; listing
/// and inspection are reads ([`READS`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Create,
    Delete { filename: String },
}

impl Request {
    fn name(&self) -> &'static str {
        match self {
            Request::Create => "create",
            Request::Delete { .. } => "delete",
        }
    }

    /// `{ "operation": "create" }` or `{ "operation": "delete", "filename":
    /// <managed name> }`.
    pub fn parse(bytes: &[u8]) -> Result<Request, String> {
        match spec::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(spec::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(spec::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(spec::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return Err("the specification must be an object".to_owned());
        }
        let [operation, filename] = root.fields(["operation", "filename"]);
        match text(operation, "operation")?.as_str() {
            "create" => Ok(Request::Create),
            "delete" => {
                let filename = text(filename, "filename")?;
                Ok(Request::Delete { filename })
            }
            other => Err(format!("unsupported Backup operation {:?}", crate::specification::shown(other))),
        }
    }
}

/// What retention established after a publication.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub limit: u64,
    /// The managed Backups counted beside the limit.
    pub counted: u64,
    pub pruned: u64,
    /// Prunings that failed, and whether the Backups could not even be
    /// listed: both warnings of a published Backup.
    pub failed: u64,
    pub unlisted: bool,
    /// Ended before every planned pruning was attempted (a stop).
    pub interrupted: bool,
}

/// What a Backup job established, retained as its result.
#[derive(Debug)]
pub struct BackupOutcome {
    pub operation: &'static str,
    /// create: `published`, `failed`, `uncertain` (the publication's outcome
    /// is unknown) or `stopped`; delete: `deleted`, `not_found`, `refused`,
    /// `failed`, `uncertain` or `stopped`.
    pub outcome: &'static str,
    /// Where a creation failed: `snapshot`, `validation` or `publication`.
    pub stage: Option<&'static str>,
    pub refusal: Option<&'static str>,
    pub errors: Vec<&'static str>,
    pub failure: Option<String>,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub created_at: Option<String>,
    /// Post-publication warnings: `directory_sync`, `staging_cleanup`,
    /// `metadata`.
    pub warnings: Vec<&'static str>,
    pub retention: Option<Retention>,
    pub progress: (u64, u64),
}

impl BackupOutcome {
    fn new(operation: &'static str) -> BackupOutcome {
        BackupOutcome {
            operation,
            outcome: "failed",
            stage: None,
            refusal: None,
            errors: Vec::new(),
            failure: None,
            filename: None,
            size_bytes: None,
            created_at: None,
            warnings: Vec::with_capacity(4),
            retention: None,
            progress: (0, 0),
        }
    }

    fn definite(&self) -> bool {
        matches!(self.outcome, "published" | "deleted" | "not_found" | "refused")
    }

    fn fail(&mut self, stage: Option<&'static str>, failure: impl fmt::Display) {
        self.outcome = "failed";
        self.stage = stage;
        self.failure = Some(bounded(failure));
    }
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    if let Some(verified) = retained.0.downcast_ref::<verification::VerifyOutcome>() {
        return Some(verified.summary());
    }
    let outcome = retained.0.downcast_ref::<BackupOutcome>()?;
    let mut summary = json!({
        "operation": outcome.operation,
        "outcome": outcome.outcome,
        "stage": outcome.stage,
        "refusal": outcome.refusal,
        "errors": outcome.errors,
        "failure": outcome.failure,
    });
    match outcome.operation {
        "create" => {
            summary["filename"] = json!(outcome.filename);
            summary["size_bytes"] = json!(outcome.size_bytes);
            summary["created_at"] = json!(outcome.created_at);
            summary["warnings"] = json!(outcome.warnings);
            summary["progress"] = json!({ "copied": outcome.progress.0, "total": outcome.progress.1 });
            summary["retention"] = outcome.retention.as_ref().map_or(Value::Null, |r| {
                json!({
                    "limit": r.limit,
                    "counted": r.counted,
                    "pruned": r.pruned,
                    "failed": r.failed,
                    "unlisted": r.unlisted,
                    "interrupted": r.interrupted,
                })
            });
        }
        _ => summary["filename"] = json!(outcome.filename),
    }
    Some(json!({ KIND: summary }))
}

/// One open, managed directory entry of the live directory.
struct Found {
    key: Key,
    size_bytes: u64,
    identity: Option<FileIdentity>,
}

/// A bounded pass over the managed directory, resumable between steps.
struct Scan {
    entries: Option<fs::ReadDir>,
    live: Live,
}

impl Scan {
    fn open(managed: &Managed) -> io::Result<Scan> {
        let entries = if managed.ready(false)? { Some(fs::read_dir(&managed.directory)?) } else { None };
        Ok(Scan { entries, live: managed.live() })
    }

    /// Examines at most `count` directory entries, handing each managed one
    /// (a regular file, not a symbolic link, not the live database) to
    /// `found`, which returns whether to go on in this step; `Ok(true)` once
    /// the directory is exhausted. An entry that vanished while examined is
    /// skipped.
    fn next(&mut self, managed: &Managed, count: usize, mut found: impl FnMut(Found) -> bool) -> io::Result<bool> {
        let Some(entries) = self.entries.as_mut() else {
            return Ok(true);
        };
        let mut examined = 0;
        while examined < count {
            let Some(entry) = entries.next() else {
                self.entries = None;
                return Ok(true);
            };
            let entry = entry?;
            examined += 1;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| is_managed(name)) else {
                continue;
            };
            let metadata = match fs::symlink_metadata(managed.directory.join(name)) {
                Ok(metadata) => metadata,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if metadata.file_type().is_symlink() || !metadata.is_file() || self.live.is(&metadata) {
                continue;
            }
            let more = found(Found {
                key: Key { modified_ms: modified_ms(&metadata), name: name.to_owned() },
                size_bytes: metadata.len(),
                identity: managed.identity_of(name, &metadata),
            });
            if !more {
                break;
            }
        }
        Ok(false)
    }
}

/// Removes the managed entry `name` if it is still the regular, non-link,
/// non-live file it was: under the name lock, so no concurrent publication
/// can have taken the name since. `Ok(None)` if it was already gone. What was
/// known of its validity is forgotten unless it is certainly still there.
fn remove(managed: &Managed, name: &str) -> Result<Option<()>, Removal> {
    let path = managed.directory.join(name);
    let _names = managed.lock();
    #[cfg(test)]
    if managed.hold.fail_removal.lock().unwrap_or_else(PoisonError::into_inner).as_deref() == Some(name) {
        return Err(Removal::Failed("injected".to_owned()));
    }
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            managed.forget(name);
            return Ok(None);
        }
        Err(e) => return Err(Removal::Failed(e.to_string())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Removal::Refused("not_regular"));
    }
    if managed.live().is(&metadata) {
        return Err(Removal::Refused("active_database"));
    }
    match fs::remove_file(&path) {
        Ok(()) => {
            managed.forget(name);
            Ok(Some(()))
        }
        Err(e) => match fs::symlink_metadata(&path) {
            // Still there: certainly not removed.
            Ok(_) => Err(Removal::Failed(e.to_string())),
            Err(_) => {
                managed.forget(name);
                Err(Removal::Uncertain(e.to_string()))
            }
        },
    }
}

#[derive(Debug)]
enum Removal {
    Refused(&'static str),
    Failed(String),
    Uncertain(String),
}

/// The wait of a copied snapshot, or of an explicit verification, for its
/// staged validation eligibility (L4-WP3-D03): one unit of the engine's staged validations, whose capacity
/// leaves at least one execution slot to other work. The wait holds no
/// worker; a stop or the session's retirement ends it like any ordinary
/// capacity wait, and the snapshot is then discarded unpublished.
fn eligibility() -> Wait {
    Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::StagedValidations, Need::count(1))] }
}

/// A creation's progress between steps.
enum Creating {
    /// Copying the snapshot.
    Copying { staging: PathBuf, online: Online, identity: [Option<String>; 2] },
    /// The copy is complete and its destination converted; it waits for its
    /// staged validation eligibility, then is validated.
    Copied { staging: PathBuf, identity: [Option<String>; 2] },
    /// The staged snapshot is valid; it is published next.
    Validated { staging: PathBuf },
    /// Published: retention counts the managed Backups.
    Counting { scan: Scan, counted: u64 },
    /// Retention prunes the oldest `remaining` Backups after `after`.
    Pruning { scan: Scan, after: Option<Key>, oldest: Option<Key>, remaining: u64 },
}

enum State {
    Waiting,
    Creating(Box<Creating>),
    Ended,
}

/// A Backup job: decodes its specification, reserves the structure it holds
/// and performs its operation in bounded steps.
pub struct Backing {
    composition: Arc<Composition>,
    grant: String,
    request: Option<Request>,
    state: State,
    outcome: Option<BackupOutcome>,
    /// The structure capacity, held from the reservation until the job ends.
    held: Option<Reservation>,
    /// The specification claim, held from the decoding until the structure
    /// capacity is.
    decoded: Option<Reservation>,
    /// Copy steps taken, and whether the test control holds this creation.
    #[cfg(test)]
    steps: u64,
    #[cfg(test)]
    holding: bool,
}

impl Backing {
    pub fn new(composition: Arc<Composition>, grant: String) -> Backing {
        Backing {
            composition,
            grant,
            request: None,
            state: State::Waiting,
            outcome: None,
            held: None,
            decoded: None,
            #[cfg(test)]
            steps: 0,
            #[cfg(test)]
            holding: false,
        }
    }

    /// What the job holds at its largest, each allocation at its capacity:
    /// its continuation and creation state; its outcome, failure text,
    /// warnings and validation errors; the names it keeps (the published
    /// one, the deleted one, and retention's cursor, oldest and kept names);
    /// the identity texts; the paths it builds (directory and name); and one
    /// open directory stream.
    pub fn structure_bytes(directory: &Path) -> u64 {
        let path = allocated(directory.as_os_str().len() + 1 + MAX_NAME_BYTES + 1 + SNAPSHOT.len() + 8);
        allocated(size_of::<Backing>())
            + allocated(size_of::<Creating>())
            + allocated(size_of::<BackupOutcome>() + 2 * size_of::<usize>())
            + allocated(MAX_DETAIL_BYTES)
            + allocated(4 * size_of::<&str>())
            + allocated(10 * size_of::<&str>())
            + 5 * allocated(MAX_NAME_BYTES)
            + 2 * allocated(64)
            + 6 * path
            + DIRECTORY_STREAM_BYTES
    }

    fn outcome(&mut self) -> &mut BackupOutcome {
        self.outcome.get_or_insert_with(|| BackupOutcome::new("unknown"))
    }

    fn managed(&self) -> Option<Arc<Managed>> {
        self.composition.backups().cloned()
    }

    /// Whether the job's staged snapshot waits for its validation
    /// eligibility ([`eligibility`]).
    fn awaits_validation(&self) -> bool {
        matches!(&self.state, State::Creating(creating) if matches!(**creating, Creating::Copied { .. }))
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        if self.grant != GRANT {
            return Next::Done(Err(bounded(format_args!("a Backup job is granted only {GRANT:?}"))));
        }
        // A creation binding authorizes only a keyed creation, never this.
        if matches!(specification.admission, SpecificationAuthority::Authorized(Bound::Creation(_))) {
            return Next::Done(Err("a creation authority binds only a keyed creation".to_owned()));
        }
        // A Restore operation is the Restore owner's (`crate::restore`),
        // under this same kind, grant and authorization.
        if let Some(restore) = crate::restore::Request::parse(&specification.bytes) {
            let request = match restore {
                Ok(request) => request,
                Err(error) => return Next::Done(Err(bounded(error))),
            };
            drop(specification);
            return crate::restore::Restoring::begin(Arc::clone(&self.composition), request);
        }
        // A Restore that is installing, awaiting its adoption's settlement or
        // unconfirmed admits Backup jobs only for that settlement.
        if self.composition.restoration().is_some_and(|authority| authority.excluding()) {
            return Next::Done(Err("the application database is being replaced or adopted; no Backup runs until its Restore settles".to_owned()));
        }
        if let Some(verify) = verification::parse(&specification.bytes) {
            let filename = match verify {
                Ok(filename) => filename,
                Err(error) => return Next::Done(Err(bounded(error))),
            };
            let crate::jobs::Specification { reservation, bytes, .. } = specification;
            drop(bytes);
            return verification::Verifying::begin(&self.composition, execution, filename, reservation);
        }
        let request = match Request::parse(&specification.bytes) {
            Ok(request) => request,
            Err(error) => return Next::Done(Err(bounded(error))),
        };
        let crate::jobs::Specification { reservation, bytes, .. } = specification;
        drop(bytes);
        self.decoded = reservation;
        let Some(managed) = self.managed() else {
            return Next::Done(Err("this composition grants no managed Backup authority".to_owned()));
        };
        self.outcome = Some(BackupOutcome::new(request.name()));
        self.request = Some(request);
        let structure = Backing::structure_bytes(managed.directory());
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::Structures, Need::new(0, structure))] })
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.state = State::Ended;
        let outcome = self.outcome.take().unwrap_or_else(|| BackupOutcome::new("unknown"));
        let settled = execution.settle_processing(
            &format!("database Backup {}", outcome.operation),
            outcome.definite(),
            outcome.failure.as_deref(),
            || Some(format!("the database Backup {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain(Arc::new(outcome));
        Next::Done(settled)
    }

    fn stopped(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let state = std::mem::replace(&mut self.state, State::Ended);
        match state {
            State::Creating(creating) => match *creating {
                Creating::Copying { staging, online, .. } => {
                    drop(online);
                    discard(&staging);
                    self.outcome().outcome = "stopped";
                }
                Creating::Copied { staging, .. } | Creating::Validated { staging } => {
                    discard(&staging);
                    self.outcome().outcome = "stopped";
                }
                // Published: the stop ends only the retention.
                Creating::Counting { .. } | Creating::Pruning { .. } => {
                    if let Some(retention) = self.outcome().retention.as_mut() {
                        retention.interrupted = true;
                    }
                }
            },
            State::Waiting | State::Ended => self.outcome().outcome = "stopped",
        }
        self.end(execution)
    }

    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, reservation: Reservation) -> Next {
        drop(self.decoded.take());
        self.held = Some(reservation);
        let (Some(managed), Some(request)) = (self.managed(), self.request.take()) else {
            return Next::Done(Err("the request was not validated".to_owned()));
        };
        if execution.stop_requested() {
            return self.stopped(execution);
        }
        match request {
            Request::Create => self.begin_creation(execution, &managed),
            Request::Delete { filename } => {
                self.delete(&managed, filename);
                self.end(execution)
            }
        }
    }

    /// Deletes the selected managed Backup `filename`: only a name of the
    /// managed shape (so no separator, traversal or staging name), only a
    /// regular file that is not a symbolic link and not the live database.
    fn delete(&mut self, managed: &Managed, filename: String) {
        let removed = if !is_managed(&filename) {
            Err(Removal::Refused("not_managed"))
        } else {
            match managed.ready(false) {
                Ok(true) => remove(managed, &filename),
                Ok(false) => Ok(None),
                Err(e) => Err(Removal::Failed(format!("the Backup directory cannot be used: {e}"))),
            }
        };
        let outcome = self.outcome();
        outcome.filename = is_managed(&filename).then_some(filename);
        match removed {
            Ok(Some(())) => outcome.outcome = "deleted",
            Ok(None) => outcome.outcome = "not_found",
            Err(Removal::Refused(reason)) => {
                outcome.outcome = "refused";
                outcome.refusal = Some(reason);
            }
            Err(Removal::Failed(e)) => outcome.fail(None, format_args!("the Backup could not be deleted: {e}")),
            Err(Removal::Uncertain(e)) => {
                outcome.outcome = "uncertain";
                outcome.failure = Some(bounded(format_args!("whether the Backup was deleted is unknown: {e}")));
            }
        }
    }

    /// Opens the private stage and both connections, begins the source's
    /// snapshot and the online Backup.
    fn begin_creation(mut self: Box<Self>, execution: &Execution<'_>, managed: &Managed) -> Next {
        match managed.ready(true) {
            Ok(_) => {}
            Err(e) => {
                self.outcome().fail(Some("snapshot"), format_args!("the Backup directory cannot be used: {e}"));
                return self.end(execution);
            }
        }
        let staging = match stage(managed) {
            Ok(staging) => staging,
            Err(e) => {
                self.outcome().fail(Some("snapshot"), format_args!("the private staging directory cannot be created: {e}"));
                return self.end(execution);
            }
        };
        match snapshot(self.composition.database(), &self.composition.generation(), &staging.join(SNAPSHOT)) {
            Ok((online, identity)) => {
                #[cfg(test)]
                {
                    use std::sync::atomic::Ordering::SeqCst;
                    self.holding = managed.hold.armed.try_update(SeqCst, SeqCst, |armed| armed.checked_sub(1)).is_ok();
                }
                self.state = State::Creating(Box::new(Creating::Copying { staging, online, identity }));
                Next::Await(self, Wait::Yield)
            }
            Err(e) => {
                discard(&staging);
                self.outcome().fail(Some("snapshot"), e);
                self.end(execution)
            }
        }
    }

    fn create_step(mut self: Box<Self>, execution: &Execution<'_>, managed: &Managed, creating: Creating) -> Next {
        #[cfg(test)]
        if matches!(creating, Creating::Copying { .. }) {
            use std::sync::atomic::Ordering::SeqCst;
            if self.holding && self.steps > 0 && !managed.hold.released.load(SeqCst) {
                managed.hold.held.fetch_add(1, SeqCst);
                self.state = State::Creating(Box::new(creating));
                return Next::Await(self, Wait::Yield);
            }
            self.steps += 1;
        }
        match creating {
            Creating::Copying { staging, mut online, identity } => match online.step(PAGES_PER_STEP) {
                Ok(stepped) => {
                    let progress = online.progress();
                    self.outcome().progress = progress;
                    execution.progress(progress.0, progress.1);
                    if stepped == Stepped::More {
                        self.state = State::Creating(Box::new(Creating::Copying { staging, online, identity }));
                        return Next::Await(self, Wait::Yield);
                    }
                    match complete(online, &staging.join(SNAPSHOT)) {
                        Ok(()) => {
                            #[cfg(test)]
                            {
                                managed.hold.copied_order.lock().unwrap_or_else(PoisonError::into_inner).push(staging.clone());
                                managed.hold.copied.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            self.state = State::Creating(Box::new(Creating::Copied { staging, identity }));
                            Next::Await(self, eligibility())
                        }
                        Err(e) => {
                            discard(&staging);
                            self.outcome().fail(Some("snapshot"), e);
                            self.end(execution)
                        }
                    }
                }
                Err(e) => {
                    drop(online);
                    discard(&staging);
                    self.outcome().fail(Some("snapshot"), e);
                    self.end(execution)
                }
            },
            // The staged validation runs only in the step its eligibility
            // grant resumes ([`Backing::validate_staged`]).
            Creating::Copied { staging, identity } => {
                self.state = State::Creating(Box::new(Creating::Copied { staging, identity }));
                Next::Await(self, eligibility())
            }
            Creating::Validated { staging } => {
                // A stop before the rename discards; once begun, the
                // publication completes and is reported.
                if execution.stop_requested() {
                    discard(&staging);
                    self.outcome().outcome = "stopped";
                    return self.end(execution);
                }
                match publish(managed, &staging) {
                    Published::Done { name, size, warnings } => {
                        let outcome = self.outcome();
                        outcome.outcome = "published";
                        outcome.created_at = crate::authentication::service::iso_timestamp(now_ms());
                        outcome.filename = Some(name);
                        outcome.size_bytes = size;
                        outcome.warnings = warnings;
                        self.begin_retention(execution, managed)
                    }
                    Published::Failed(e) => {
                        discard(&staging);
                        self.outcome().fail(Some("publication"), e);
                        self.end(execution)
                    }
                    Published::Uncertain(e) => {
                        let outcome = self.outcome();
                        outcome.outcome = "uncertain";
                        outcome.stage = Some("publication");
                        outcome.failure = Some(bounded(e));
                        self.end(execution)
                    }
                }
            }
            Creating::Counting { mut scan, mut counted } => {
                match scan.next(managed, ENTRIES_PER_STEP, |_| {
                    counted += 1;
                    true
                }) {
                    Ok(false) => {
                        self.state = State::Creating(Box::new(Creating::Counting { scan, counted }));
                        Next::Await(self, Wait::Yield)
                    }
                    Ok(true) => {
                        let limit = managed.retention;
                        if let Some(retention) = self.outcome().retention.as_mut() {
                            retention.counted = counted;
                        }
                        let remaining = counted.saturating_sub(limit);
                        self.prune_from(execution, managed, None, remaining)
                    }
                    Err(_) => self.unlisted(execution),
                }
            }
            Creating::Pruning { mut scan, after, mut oldest, remaining } => {
                let keep = self.outcome.as_ref().and_then(|o| o.filename.clone()).unwrap_or_default();
                let finished = scan.next(managed, ENTRIES_PER_STEP, |found| {
                    let later = after.as_ref().is_none_or(|after| found.key > *after);
                    if later && found.key.name != keep && oldest.as_ref().is_none_or(|oldest| found.key < *oldest) {
                        oldest = Some(found.key);
                    }
                    true
                });
                match finished {
                    Ok(false) => {
                        self.state = State::Creating(Box::new(Creating::Pruning { scan, after, oldest, remaining }));
                        Next::Await(self, Wait::Yield)
                    }
                    Ok(true) => {
                        let Some(oldest) = oldest else {
                            return self.end(execution);
                        };
                        let removed = remove(managed, &oldest.name);
                        if let Some(retention) = self.outcome().retention.as_mut() {
                            match removed {
                                Ok(Some(())) => retention.pruned += 1,
                                // Already gone: another pruning took it.
                                Ok(None) => {}
                                Err(_) => retention.failed += 1,
                            }
                        }
                        self.prune_from(execution, managed, Some(oldest), remaining - 1)
                    }
                    Err(_) => self.unlisted(execution),
                }
            }
        }
    }

    /// Validates the staged snapshot under `unit`, its staged validation
    /// eligibility (L4-WP3-D03), which is given back as soon as the check
    /// and the identity comparison have ended, whatever their outcome.
    fn validate_staged(mut self: Box<Self>, execution: &Execution<'_>, unit: Reservation) -> Next {
        let (staging, identity) = match std::mem::replace(&mut self.state, State::Ended) {
            State::Creating(creating) => match *creating {
                Creating::Copied { staging, identity } => (staging, identity),
                other => {
                    self.state = State::Creating(Box::new(other));
                    return Next::Done(Err("a Backup job was granted a validation it does not wait for".to_owned()));
                }
            },
            other => {
                self.state = other;
                return Next::Done(Err("a Backup job was granted a validation it does not wait for".to_owned()));
            }
        };
        if execution.stop_requested() {
            drop(unit);
            self.state = State::Creating(Box::new(Creating::Copied { staging, identity }));
            return self.stopped(execution);
        }
        #[cfg(test)]
        if let Some(managed) = self.managed() {
            managed.hold.validated_order.lock().unwrap_or_else(PoisonError::into_inner).push(staging.clone());
            let alter = managed.hold.staged.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(alter) = alter {
                alter(&staging.join(SNAPSHOT));
            }
        }
        let staged = staging.join(SNAPSHOT);
        // The job's stop (a cancellation or the session's retirement)
        // interrupts the integrity check, whose connection is closed before
        // the staging is removed: the snapshot is unpublished, never
        // reported invalid.
        let validated = check(&staged, &execution.stop_signal());
        let carried = match &validated {
            Validated { validation: Validation::Checked(validity), closed: true } if validity.valid() => {
                Some(open_backup(&staged).and_then(|conn| identity_of(&conn)))
            }
            _ => None,
        };
        drop(unit);
        let validity = match validated {
            Validated { validation: Validation::Interrupted, .. } => {
                discard(&staging);
                self.outcome().outcome = "stopped";
                return self.end(execution);
            }
            Validated { closed: false, .. } => {
                discard(&staging);
                self.outcome().fail(Some("validation"), "the snapshot's validation connection did not close");
                return self.end(execution);
            }
            Validated { validation: Validation::Checked(validity), closed: true } => validity,
        };
        if !validity.valid() {
            discard(&staging);
            let outcome = self.outcome();
            outcome.fail(Some("validation"), "the snapshot failed validation and was discarded");
            outcome.errors = validity.errors;
            return self.end(execution);
        }
        match carried {
            Some(Ok(carried)) if carried == identity => {
                self.state = State::Creating(Box::new(Creating::Validated { staging }));
                Next::Await(self, Wait::Yield)
            }
            Some(Ok(_)) => {
                discard(&staging);
                self.outcome().fail(Some("validation"), "the snapshot does not carry the source's generation and identity");
                self.end(execution)
            }
            Some(Err(e)) => {
                discard(&staging);
                self.outcome().fail(Some("validation"), format_args!("the snapshot's identity cannot be read: {e}"));
                self.end(execution)
            }
            None => {
                discard(&staging);
                self.outcome().fail(Some("validation"), "the snapshot's identity was not compared");
                self.end(execution)
            }
        }
    }

    fn begin_retention(mut self: Box<Self>, execution: &Execution<'_>, managed: &Managed) -> Next {
        let limit = managed.retention;
        self.outcome().retention = Some(Retention { limit, ..Retention::default() });
        if limit == 0 {
            return self.end(execution);
        }
        match Scan::open(managed) {
            Ok(scan) => {
                self.state = State::Creating(Box::new(Creating::Counting { scan, counted: 0 }));
                Next::Await(self, Wait::Yield)
            }
            Err(_) => self.unlisted(execution),
        }
    }

    fn prune_from(mut self: Box<Self>, execution: &Execution<'_>, managed: &Managed, after: Option<Key>, remaining: u64) -> Next {
        if remaining == 0 {
            return self.end(execution);
        }
        match Scan::open(managed) {
            Ok(scan) => {
                self.state = State::Creating(Box::new(Creating::Pruning { scan, after, oldest: None, remaining }));
                Next::Await(self, Wait::Yield)
            }
            Err(_) => self.unlisted(execution),
        }
    }

    fn unlisted(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if let Some(retention) = self.outcome().retention.as_mut() {
            retention.unlisted = true;
        }
        self.end(execution)
    }
}

/// The records-only reads of the managed Backups, served by the session's
/// read service: a listing page (`backup_list`) and one Backup
/// (`backup_inspect`). They change nothing and open no Backup, so they are
/// request-bound reads without CSRF, as the Settings pages that show them are
/// `GET` pages; creation, deletion and verification are CSRF-protected jobs.
pub const READS: [&str; 2] = ["backup_list", "backup_inspect"];

/// The error code of a read that could not inspect the managed directory.
pub const READ_FAILED: &str = "backup_unavailable";

/// Validates one Backup read request (decoded whole) and returns its read.
///
/// `backup_list` (`{ "limit": 1..=PAGE_LIMIT, "after"?: null | { "name",
/// "modified_ms" }, "before"?: null | { "name", "modified_ms" } }`, at most
/// one cursor) answers `{ "type": "backup_list", "entries": [{ "filename",
/// "created_at", "modified_ms", "size_bytes", "verification": { "status",
/// "completed_at" } }], "total", "newer", "older", "next", "previous",
/// "verification_counts": { "verified", "failed", "unverified",
/// "unavailable", "verifying" } }`: at most `limit` managed Backups, newest
/// first, the newest older than `after`, the oldest newer than `before`, or
/// the newest of all; `total` every managed Backup enumerated, the counts
/// those of each status, adding up to it, `newer` and `older` those newer and older than the page (for an empty page, those on
/// either side of its cursor), `next` the `after` cursor of the older page
/// and `previous` the `before` cursor of the newer page, each null when
/// nothing lies that way. One page enumerates the whole directory holding at
/// most `limit + 1` entries, so nothing is silently truncated and nothing
/// accumulates with the number of Backups.
///
/// `backup_inspect` (`{ "filename" }`) answers `{ "type":
/// "backup_inspect", "filename", "entry", "verification" }`: `entry` the
/// listing metadata of the Backup and `verification` its `status`,
/// `completed_at` and [`check`]'s `errors` when it `failed`, or both null
/// when a listing does not present it: not a managed Backup any more, or the
/// live database. Nothing is opened or listed for it.
///
/// Both run on the read service as Backup reads
/// ([`crate::reads::Reads::submit_backup`]): no connection or read
/// transaction of the application database is opened or held for them.
/// The service's retirement interrupts a listing between its steps, and it is
/// then answered as unserved (`read_unavailable`), never as a partial listing
/// or with partial counts.
pub fn read(managed: Arc<Managed>, kind: &str, object: &serde_json::Map<String, Value>) -> Result<crate::reads::BackupRead, (&'static str, String)> {
    let malformed = |message: String| ("malformed_message", message);
    match kind {
        "backup_list" => {
            let limit = object
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|limit| usize::try_from(limit).ok())
                .filter(|limit| (1..=PAGE_LIMIT).contains(limit))
                .ok_or_else(|| malformed(format!("\"backup_list\" requires an integer \"limit\" from 1 to {PAGE_LIMIT}")))?;
            let key = |field: &str| -> Result<Option<Key>, (&'static str, String)> {
                match object.get(field) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::Object(cursor)) => {
                        let name = cursor
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|name| is_managed(name))
                            .ok_or_else(|| malformed(format!("\"{field}.name\" must be a managed Backup name")))?;
                        let modified_ms = cursor
                            .get("modified_ms")
                            .and_then(Value::as_i64)
                            .ok_or_else(|| malformed(format!("\"{field}.modified_ms\" must be an integer")))?;
                        Ok(Some(Key { modified_ms, name: name.to_owned() }))
                    }
                    Some(_) => Err(malformed(format!("\"{field}\" must be null or an object"))),
                }
            };
            let cursor = match (key("after")?, key("before")?) {
                (None, None) => None,
                (Some(after), None) => Some(Cursor::After(after)),
                (None, Some(before)) => Some(Cursor::Before(before)),
                (Some(_), Some(_)) => return Err(malformed("\"backup_list\" takes at most one of \"after\" and \"before\"".to_owned())),
            };
            Ok(Box::new(move |serving| {
                list_page(&managed, cursor.as_ref(), limit, &serving.retirement()).map_err(|unserved| match unserved {
                    Unserved::Failed(e) => (READ_FAILED, bounded(format_args!("the Backup directory cannot be listed: {e}"))),
                    Unserved::Interrupted => unserved_answer(),
                })
            }))
        }
        "backup_inspect" => {
            let filename = object
                .get("filename")
                .and_then(Value::as_str)
                .filter(|name| is_managed(name))
                .ok_or_else(|| malformed("\"backup_inspect\" requires a managed Backup \"filename\"".to_owned()))?
                .to_owned();
            Ok(Box::new(move |_| {
                inspect(&managed, &filename).map_err(|e| (READ_FAILED, bounded(format_args!("the Backup cannot be inspected: {e}"))))
            }))
        }
        other => Err(("unsupported_message", format!("unsupported message type {:?}", crate::specification::shown(other)))),
    }
}

/// Why a Backup read answered nothing.
#[derive(Debug)]
enum Unserved {
    Failed(io::Error),
    /// The read service retired while it ran.
    Interrupted,
}

impl From<io::Error> for Unserved {
    fn from(e: io::Error) -> Unserved {
        Unserved::Failed(e)
    }
}

/// The answer of a Backup read the read service's retirement interrupted:
/// what a read the retirement ended before it was served is answered.
fn unserved_answer() -> (&'static str, String) {
    ("read_unavailable", "the session ended while the read was served".to_owned())
}

/// One listed Backup.
struct Listed {
    key: Key,
    size_bytes: u64,
    observed: Observed,
}

/// Where a listing page lies (L4-WP3-D04): the newest entries strictly older
/// than an `After` key, or the oldest entries strictly newer than a `Before`
/// key; without one, the newest entries.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Cursor {
    After(Key),
    Before(Key),
}

/// The listing metadata of a managed entry, as a page and an inspection
/// present it.
fn entry_json(key: &Key, size_bytes: u64) -> Value {
    json!({
        "filename": key.name,
        "created_at": crate::authentication::service::iso_timestamp(key.modified_ms),
        "modified_ms": key.modified_ms,
        "size_bytes": size_bytes,
    })
}

/// What is known of a managed entry's validity, as a page presents it: a page
/// has no room for the messages of a failed one, which its inspection has.
fn observed_json(observed: Observed) -> Value {
    json!({
        "status": observed.status.name(),
        "completed_at": observed.completed_at_ms.and_then(crate::authentication::service::iso_timestamp),
    })
}

fn cursor_json(key: &Key) -> Value {
    json!({ "name": key.name, "modified_ms": key.modified_ms })
}

/// One page of the managed listing at `cursor`, newest first, with the
/// counts of managed entries newer and older than the page, so every entry
/// stays reachable from any page and an empty page still tells what exists.
/// Every entry is counted by what is known of its validity in the same pass.
/// The scan holds at most `limit + 1` entries and a few counters, however
/// many Backups the directory holds. `stop` is observed before the scan and
/// between its steps of [`ENTRIES_PER_STEP`] entries; once observed, nothing
/// of the scan is answered.
fn list_page(managed: &Managed, cursor: Option<&Cursor>, limit: usize, stop: &StopSignal) -> Result<Value, Unserved> {
    if stop.stopping() {
        return Err(Unserved::Interrupted);
    }
    let mut scan = Scan::open(managed)?;
    let mut page: Vec<Listed> = Vec::with_capacity(limit + 1);
    // `beyond`: entries on the cursor's own side (the cursor entry itself
    // included); `left`: candidates the page left out on its far side.
    let (mut total, mut beyond, mut left) = (0u64, 0u64, 0u64);
    let mut counts = [0u64; Status::ALL.len()];
    #[cfg(test)]
    let mut step = 0;
    loop {
        #[cfg(test)]
        {
            managed.hold.listing_step(step);
            step += 1;
        }
        if stop.stopping() {
            return Err(Unserved::Interrupted);
        }
        let finished = scan.next(managed, ENTRIES_PER_STEP, |found| {
            total += 1;
            let observed = managed.observed(&found.key.name, found.identity, false);
            for (status, count) in Status::ALL.iter().zip(counts.iter_mut()) {
                *count += u64::from(*status == observed.status);
            }
            let candidate = match cursor {
                None => true,
                Some(Cursor::After(after)) => found.key < *after,
                Some(Cursor::Before(before)) => found.key > *before,
            };
            if !candidate {
                beyond += 1;
                return true;
            }
            // Newest first. Beyond `limit`, the entry farthest from the
            // cursor is left out: the oldest after a newer cursor (or none),
            // the newest before an older one.
            let at = page.partition_point(|listed| listed.key > found.key);
            page.insert(at, Listed { key: found.key, size_bytes: found.size_bytes, observed });
            #[cfg(test)]
            managed.hold.listing_peak.fetch_max(page.len(), std::sync::atomic::Ordering::SeqCst);
            if page.len() > limit {
                match cursor {
                    Some(Cursor::Before(_)) => drop(page.remove(0)),
                    _ => drop(page.pop()),
                }
                left += 1;
            }
            true
        })?;
        if finished {
            break;
        }
    }
    let (newer, older) = match cursor {
        Some(Cursor::Before(_)) => (left, beyond),
        _ => (beyond, left),
    };
    let next = if older > 0 { page.last().map(|listed| cursor_json(&listed.key)) } else { None };
    let previous = if newer > 0 { page.first().map(|listed| cursor_json(&listed.key)) } else { None };
    let entries: Vec<Value> = page
        .iter()
        .map(|listed| {
            let mut entry = entry_json(&listed.key, listed.size_bytes);
            entry["verification"] = observed_json(listed.observed);
            entry
        })
        .collect();
    let counts: serde_json::Map<String, Value> =
        Status::ALL.iter().zip(counts).map(|(status, count)| (status.name().to_owned(), count.into())).collect();
    Ok(json!({
        "type": "backup_list",
        "entries": entries,
        "total": total,
        "newer": newer,
        "older": older,
        "next": next,
        "previous": previous,
        "verification_counts": counts,
    }))
}

/// The managed Backup `name` with what is known of its validity: its metadata
/// is read once, nothing is opened and no other Backup is looked at
/// (L4-WP3-D04). Only an entry a listing presents is one (a regular file, not
/// a symbolic link, not the live database).
fn inspect(managed: &Managed, name: &str) -> io::Result<Value> {
    let answer = |entry: Value, verification: Value| {
        json!({ "type": "backup_inspect", "filename": name, "entry": entry, "verification": verification })
    };
    if !managed.ready(false)? {
        return Ok(answer(Value::Null, Value::Null));
    }
    let metadata = match fs::symlink_metadata(managed.directory.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(answer(Value::Null, Value::Null)),
        metadata => metadata?,
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || managed.is_live(&metadata) {
        return Ok(answer(Value::Null, Value::Null));
    }
    let observed = managed.observed(name, managed.identity_of(name, &metadata), true);
    let mut verification = observed_json(observed);
    verification["errors"] = json!(errors_of(observed.error_bits));
    let key = Key { modified_ms: modified_ms(&metadata), name: name.to_owned() };
    Ok(answer(entry_json(&key, metadata.len()), verification))
}

/// Creates a fresh private staging directory in the managed directory.
fn stage(managed: &Managed) -> io::Result<PathBuf> {
    let mut last = io::Error::other("no staging name was tried");
    for _ in 0..STAGING_ATTEMPTS {
        let mut random = [0u8; 8];
        rustix::rand::getrandom(&mut random, rustix::rand::GetRandomFlags::empty()).map_err(io::Error::from)?;
        let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = managed.directory.join(format!("{STAGING_PREFIX}{name}"));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Removes a private staging directory this job created, with whatever it
/// holds (its snapshot and that snapshot's own sidecars).
fn discard(staging: &Path) -> bool {
    fs::remove_dir_all(staging).is_ok()
}

/// Opens the source snapshot of `database` (an existing file, never
/// created), confirms in it that it holds `generation`, and begins the
/// online Backup into a new `destination`. Returns the copy and the
/// snapshot's generation and identity texts.
fn snapshot(database: &Path, generation: &str, destination: &Path) -> Result<(Online, [Option<String>; 2]), String> {
    let source = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| format!("the application database cannot be opened for its snapshot: {e}"))?;
    let prepared = (|| -> rusqlite::Result<[Option<String>; 2]> {
        source.busy_timeout(crate::persistence::BUSY_TIMEOUT)?;
        source.pragma_update(None, "query_only", true)?;
        // One deferred read transaction, begun by its first read and held
        // until the copy ends: the snapshot every step copies.
        source.execute_batch("BEGIN DEFERRED")?;
        identity_of(&source)
    })();
    let identity = prepared.map_err(|e| format!("the application database snapshot cannot begin: {e}"))?;
    if identity[0].as_deref() != Some(generation) {
        return Err("the application database is not the generation this session was started for".to_owned());
    }
    let destination = Connection::open_with_flags(
        destination,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| format!("the snapshot destination cannot be created: {e}"))?;
    let online = Online::begin(source, destination)?;
    Ok((online, identity))
}

/// Finishes a completed copy, ends the source's snapshot, closes both
/// connections, converts the destination to a standalone rollback-journal
/// file and removes its own sidecars.
fn complete(online: Online, staged: &Path) -> Result<(), String> {
    let (source, destination) = online.finish()?;
    let _ = source.execute_batch("COMMIT");
    source.close().map_err(|(_, e)| format!("the snapshot source did not close: {e}"))?;
    destination.close().map_err(|(_, e)| format!("the snapshot destination did not close: {e}"))?;
    let conn = Connection::open_with_flags(staged, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|e| format!("the snapshot cannot be reopened: {e}"))?;
    let journal: String = conn
        .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))
        .map_err(|e| format!("the snapshot cannot be made standalone: {e}"))?;
    conn.close().map_err(|(_, e)| format!("the snapshot did not close: {e}"))?;
    if !journal.eq_ignore_ascii_case("delete") {
        return Err(format!("the snapshot's journal mode is {journal}, expected delete"));
    }
    for sidecar in ["-wal", "-shm", "-journal"] {
        let mut path = staged.as_os_str().to_owned();
        path.push(sidecar);
        match fs::remove_file(PathBuf::from(path)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("a snapshot sidecar cannot be removed: {e}")),
        }
    }
    Ok(())
}

enum Published {
    Done { name: String, size: Option<u64>, warnings: Vec<&'static str> },
    Failed(String),
    Uncertain(String),
}

/// Synchronizes the validated staged snapshot and publishes it under the
/// first free managed name of now, never replacing anything, then removes
/// the staging directory.
fn publish(managed: &Managed, staging: &Path) -> Published {
    publish_at(managed, staging, now_ms())
}

/// [`publish`] under the managed names of the time `ms`.
fn publish_at(managed: &Managed, staging: &Path, ms: i64) -> Published {
    let staged = staging.join(SNAPSHOT);
    if let Err(e) = fs::File::open(&staged).and_then(|file| file.sync_all()) {
        return Published::Failed(format!("the snapshot cannot be synchronized: {e}"));
    }
    let names = managed.lock();
    let mut published = None;
    for suffix in 0..MAX_SUFFIXES {
        let Some(name) = published_name(ms, suffix) else {
            return Published::Failed("no managed name can be formed for the current time".to_owned());
        };
        let target = managed.directory.join(&name);
        match rustix::fs::renameat_with(rustix::fs::CWD, &staged, rustix::fs::CWD, &target, rustix::fs::RenameFlags::NOREPLACE) {
            Ok(()) => {
                published = Some((name, target));
                break;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(errno) => {
                return match fs::symlink_metadata(&staged) {
                    Ok(_) => Published::Failed(format!("the snapshot could not be published: {errno}")),
                    Err(_) => Published::Uncertain(format!("the snapshot's publication is not confirmed: {errno}")),
                };
            }
        }
    }
    if let Some((name, _)) = &published {
        managed.forget(name);
    }
    drop(names);
    let Some((name, target)) = published else {
        return Published::Failed(format!("no free managed name after {MAX_SUFFIXES} numeric suffixes"));
    };
    let mut warnings = Vec::with_capacity(4);
    if fs::File::open(&managed.directory).and_then(|dir| dir.sync_all()).is_err() {
        warnings.push("directory_sync");
    }
    if !discard(staging) {
        warnings.push("staging_cleanup");
    }
    let size = match fs::symlink_metadata(&target) {
        Ok(metadata) => Some(metadata.len()),
        Err(_) => {
            warnings.push("metadata");
            None
        }
    };
    Published::Done { name, size, warnings }
}

impl Continuation for Backing {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// The specification is a few hundred bytes at most; decoding it holds
    /// what an Archive decoding of its size would.
    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    /// Database snapshots only: no project grant and no footprint, so it
    /// excludes nothing of any project and is refused every physical call.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match &self.state {
                State::Waiting => "waiting",
                State::Creating(creating) => match **creating {
                    Creating::Copying { .. } => "copying",
                    Creating::Copied { .. } => "validating",
                    Creating::Validated { .. } => "publishing",
                    Creating::Counting { .. } | Creating::Pruning { .. } => "retention",
                },
                State::Ended => "ended",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Reserved(reservation) if self.awaits_validation() => self.validate_staged(execution, reservation),
            Completion::Reserved(reservation) => self.reserved(execution, reservation),
            Completion::Resumed => {
                let Some(managed) = self.managed() else {
                    return Next::Done(Err("this composition grants no managed Backup authority".to_owned()));
                };
                // A stop or the retirement ends the operation at this step
                // boundary; a creation already published finishes only its
                // reporting.
                if execution.stop_requested() {
                    return self.stopped(execution);
                }
                match std::mem::replace(&mut self.state, State::Ended) {
                    State::Creating(creating) => self.create_step(execution, &managed, *creating),
                    State::Waiting | State::Ended => Next::Done(Err("a Backup job resumed with nothing to do".to_owned())),
                }
            }
            Completion::Stopped | Completion::Retired => self.stopped(execution),
            // A staged snapshot that can never be validated is discarded,
            // unpublished.
            Completion::Unreservable(exhausted) if self.awaits_validation() => {
                if let State::Creating(creating) = std::mem::replace(&mut self.state, State::Ended)
                    && let Creating::Copied { staging, .. } = *creating
                {
                    discard(&staging);
                }
                self.outcome().fail(Some("validation"), format_args!("the snapshot's validation can never be scheduled: {exhausted}"));
                self.end(execution)
            }
            Completion::Unreservable(exhausted) => Next::Done(Err(format!("the Backup job's capacity can never be reserved: {exhausted}"))),
            Completion::Started | Completion::Joined => Next::Done(Err("a Backup job is admitted only gated".to_owned())),
            other => Next::Done(Err(format!("a Backup job waits for no {other:?}"))),
        }
    }
}
