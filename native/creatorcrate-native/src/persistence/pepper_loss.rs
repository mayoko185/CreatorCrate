//! The application database side of the irrecoverable-pepper replacement
//! (NAA-WP7-C-D02, D07, D08 with C-R03 to C-R05, as corrected by
//! NAA-WP7-C-C1 and, for the database's identity, NAA-WP7-C-D11):
//! authoritative, non-mutating examination and aggregate accounting of the
//! existing `creation_operations` ledger (migration 049), the canonical
//! digest that binds an exact closure population, the enrollment of the
//! database's logical identity, and the separately authorized historical
//! no-effect closure. No schema of its own, no second ledger and no second
//! writer: closure is the ledger's own `accepted → closed` transition, and
//! enrollment the one reserved `app_meta` entry ([`identity::IDENTITY_KEY`]),
//! both written through the native [`Store`] writer under the installation's
//! exclusive ownership.
//!
//! **Two identities** (D11.1, D11.2). The database's durable identity is its
//! logical identity ([`DatabaseIdentity`]), read from its contents and
//! validated before anything relies on it: it is what the durable intent
//! binds, and what every invocation, whatever its storage's device numbering,
//! establishes again. The main file's device and inode ([`DatabaseId`]) are
//! runtime continuity within one invocation only: examination, opening,
//! transactions, settlement and final verification of one invocation must
//! all reach the file its examination found, but a later invocation (after a
//! restart or a remount) establishes its own.
//!
//! **Authoritative access** (one contract for every opening). Before any
//! SQLite connection, the database's directory is opened once and every
//! object is examined relative to it without following a symbolic link: the
//! main file must be a regular, single-linked file of the effective user
//! (its runtime [`DatabaseId`] recorded); `<database>-journal` must not exist (the application's
//! database is always in WAL mode, so any rollback journal is unresolved,
//! [`Refusal::RollbackJournal`], and anything else at that name is an
//! unsupported object); `<database>-wal` and `<database>-shm`, where present,
//! must be regular, single-linked files of the user ([`Refusal::JournalObject`]
//! otherwise: never treated as an ordinary pending log). A log with frames
//! is pending ([`Refusal::Pending`] wherever settlement is not the
//! attempt's own). The installation owner's foreign-holder probe refuses a
//! process holding the database's or its shared memory's locks (a momentary,
//! partial observation: it never establishes that no external writer
//! exists; installation files are not modified by other applications during
//! an active operation, the deployment's assumption). The main file is then
//! opened relative to the directory without following a link, its identity
//! required unchanged and its header an SQLite database in WAL mode.
//!
//! Only a settled database (no rollback journal, no log or an empty one) is
//! read through SQLite's `immutable` read-only URI, opened with
//! `SQLITE_OPEN_NOFOLLOW`: nothing is locked, created, checkpointed, rolled
//! back or written. The connection's own descriptor must be the only one of
//! the process referring to the examined identity (file-identity
//! continuity; a path comparison is not enough), and after reading, the
//! objects are examined again and must be unchanged and still settled. The
//! writer ([`close`], [`enroll`]) opens with `SQLITE_OPEN_NOFOLLOW` and is
//! held to the same continuity before anything is written. A malformed or
//! contradictory logical identity refuses every access
//! ([`Refusal::InvalidIdentity`]); it is never treated as absent.
//!
//! **Pending log** (D11.5). An immutable read of the main file omits what
//! the write-ahead log committed, so it never establishes the database's
//! state. Where settling the log is the attempt's own, the committed logical
//! identity is established before any writable access, in two steps: the
//! main file's own identity, read immutably, must already be the bound one
//! (the identity was enrolled and checkpointed into the main file before the
//! commitment, and closure never writes `app_meta`), which refuses a foreign
//! main file before SQLite reads its log; then one read-only connection,
//! which reads the log as committed and whose checkpoint on close is
//! disabled, must find the bound identity and creation generation in the
//! log-inclusive state. Only SQLite's derived shared-memory index may be
//! rebuilt by that read; the main file and the log are not written. The
//! writer then confirms the identity, generation and exact population again
//! in its own snapshot, with its own checkpoint on close disabled until all
//! of them are confirmed, so a refusal leaves the log and the main file as
//! they were.
//!
//! **Enrollment** ([`enroll`], D11.3). Only for a settled database without
//! an identity, only from the confirmed replacement: one writer transaction
//! re-reads the identity's absence and the exact confirmed population (the
//! generation is confirmed by every transaction) and inserts the proposed
//! identity; an established identity is never overwritten. The writer is
//! closed checked, the database must be settled again on the same file, and
//! an authoritative reopening must find exactly the proposed identity with
//! the confirmed generation, population and accounting. An uncertain commit
//! is reconciled the same way, for exactly the proposed identity, never by
//! writing another.
//!
//! **Accounting** ([`Accounting`]) is one aggregate statement over the
//! ledger in the ledger's own terms, plus aggregate counts of outstanding
//! Page Undo receipts and unsettled native operations: constant memory, no
//! row materialized.
//!
//! **Closure eligibility** (C-R04). Only an `accepted` row of the database's
//! current creation generation whose operation type is in
//! [`DATABASE_MODEL_TYPES`] is ever closed. For those types the historical
//! execution model is the atomic `database` model: every production
//! adapter of every such type has declared `execution: 'database'` since the
//! type was registered, and native completion of disabled categories
//! executes inside the completion transaction's savepoint (`category::ledger`).
//! So the business effect and the `committed` receipt commit together, and
//! an `accepted` row positively had no business or physical effect. No
//! native durable operation, recovery job or continuation references a
//! creation operation, so no independent execution or settlement authority
//! can produce its effect later; once `closed` the ledger's own triggers make
//! it terminal and immutable, and every delivery path executes only an
//! `accepted` row. Earlier-generation rows, `issued` rows and rows of any
//! other type are never closed. Nothing infers either proof from the lost
//! pepper, a missing owner, ticket, session or response, an interruption or
//! elapsed time.
//!
//! **Population** ([`Population`]). The canonical SHA-256 digest, under
//! [`POPULATION_LABEL`], of the generation and every eligible row that is
//! still `accepted` or was closed with [`CLOSED_AFTER_PEPPER_LOSS`], in
//! operation-id order (the primary key's own index), each row as its
//! length-prefixed operation id, owner key, type, scope, issue time,
//! deadline, acceptance time, fingerprint version and fingerprint, then the
//! row count. Closure changes none of those fields, so the digest is the same
//! before, during and after closure, and two populations with equal counts
//! but different rows differ. Rows a previous replacement closed in the same
//! generation are part of it as closed rows (terminal, never closed again).
//!
//! **Closure** ([`close`]), one writer session under the installation's
//! continuous ownership: the complete population is recomputed once and
//! required to be the bound one, with counts reconciling exactly against
//! the bound baseline (`pending` and previously `closed` at authorization);
//! then bounded pages of at most [`CLOSURE_PAGE`] rows advance through a
//! typed operation-id keyset cursor in the primary key's order
//! (`operation_id > cursor`), each page selecting and closing exactly its
//! rows in one transaction whose statements recheck the generation, the
//! state and the type; the cursor advances only after the page's commit is
//! confirmed, and an uncertain commit stops the sweep (the authoritative
//! rows decide on resumption, which begins with a new complete
//! verification). After the last page the complete population is recomputed
//! once more and must be the bound digest with nothing pending. The
//! connection is closed checked and the objects examined again: only a
//! settled database (its log checkpointed and removed or empty) with the
//! same identity completes the closure. One sweep thus costs two complete
//! traversals plus pages whose index range scans together cover the ledger
//! once.

use std::ffi::{CStr, OsStr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, params};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use sha2::Digest as _;

pub use super::identity::{DatabaseIdentity, Standing};
use super::identity;
use super::records::Write;
use super::{Attempted, PersistenceError, Store, schema};
use crate::specification::ALLOCATION_OVERHEAD;

/// The reserved outcome code of a closure after a declared pepper loss
/// (NAA-WP7-C-D08). The Node.js orchestrator reserves it too, so no adapter
/// can produce it.
pub const CLOSED_AFTER_PEPPER_LOSS: &str = "CLOSED_AFTER_PEPPER_LOSS";

/// The most rows one closure transaction closes (C-R05): a page limit, not a
/// limit on the historical rows closed in all.
pub const CLOSURE_PAGE: i64 = 500;

/// The population digest's domain label.
pub const POPULATION_LABEL: &[u8] = b"creatorcrate-pepper-loss-closure-population-v1";

/// The longest configured database path examined (the kernel's `PATH_MAX`):
/// a longer one is refused before anything is copied from it.
pub const PATH_LIMIT: usize = 4096;

/// The most bytes of one formatted SQL statement of this module, its type
/// list included (`the_working_terms_bound_every_formatted_statement`).
const SQL_BYTES: u64 = 4096;

/// The listing buffer of the process's descriptor table, read by the
/// holder probe and the continuity check (`rustix`'s directory buffer of 32
/// entries, grown only on `EINVAL`), with its allocation.
const LISTING_BYTES: u64 = 2048;

/// The Rust working set of an authoritative access beside the connection
/// allowance, structurally: at most eight path-sized buffers at once (the
/// holder probe's database and shared-memory paths and their system-call
/// copies; or the immutable URI, at most three bytes per path byte, and its
/// C copy; or the writer's path copy and the reference's three sibling
/// paths), four formatted statements, and the descriptor-table listing.
/// Object names are examined in fixed stack buffers and the cursor is a
/// fixed 32-byte array, so nothing else grows with the ledger.
pub const WORKING_BYTES: u64 =
    8 * (PATH_LIMIT as u64 + 64 + ALLOCATION_OVERHEAD) + 4 * (SQL_BYTES + ALLOCATION_OVERHEAD) + LISTING_BYTES;

/// Every creation operation type whose production adapter declares, and has
/// always declared, the atomic `database` execution model (see the module
/// documentation). A Node.js test keeps this list equal to the registered
/// adapters of that model; a type absent from it is never closed.
pub const DATABASE_MODEL_TYPES: [&str; 16] = [
    "notes.book.create",
    "notes.chapter.create",
    "notes.page.create",
    "notes.project-note.create",
    "processing.preset.create",
    "processing.preset.import",
    "projects.asset-category.disabled.create",
    "releases.category-release.create",
    "releases.release.create",
    "releases.selected-assets-release.create",
    "releases.signature.create",
    "releases.social-prep.activate",
    "releases.social-prep.reissue",
    "settings.asset-category-default.create",
    "settings.project-option.create",
    "settings.tag.create",
];

/// The SQL list of [`DATABASE_MODEL_TYPES`] (constant text, never input).
fn types_sql() -> String {
    let quoted: Vec<String> = DATABASE_MODEL_TYPES.iter().map(|kind| format!("'{kind}'")).collect();
    format!("({})", quoted.join(", "))
}

/// The application tables the accounting reads (migrations 046 and 049;
/// `native_operations` is part of the validated native schema).
const LEDGER_TABLES: [&str; 2] = ["creation_operations", "note_deletion_snapshots"];

/// The database file's runtime filesystem identity, its device and inode:
/// continuity within one invocation only, never a durable identity (a
/// remount may legitimately change it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseId {
    pub device: u64,
    pub inode: u64,
}

impl DatabaseId {
    fn of(stat: &Stat) -> DatabaseId {
        DatabaseId { device: u64::from(stat.st_dev), inode: u64::from(stat.st_ino) }
    }
}

/// The installation owner's exclusion facilities this module relies on,
/// supplied by the caller that holds the installation.
pub trait Custody {
    /// Refuses while another process holds a conflicting lock of the
    /// database at `path` or of its WAL shared memory
    /// ([`Refusal::Holder`]), or while that cannot be inspected
    /// ([`Refusal::Unavailable`]: never treated as a holder).
    fn refuse_holders(&self, path: &Path) -> Result<(), Refusal>;
    /// How many descriptors of this process refer to the object `id`.
    fn descriptors(&self, id: DatabaseId) -> Result<usize, String>;
}

/// Aggregate counts in the ledger's own terms. Nothing here identifies an
/// operation, an owner or a payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accounting {
    /// Current generation, `issued`, before the admission deadline.
    pub issued: u64,
    /// Current generation, `issued`, at or past the deadline (removed by
    /// the existing bounded cleanup, never by this procedure).
    pub issued_expired: u64,
    /// Current generation, `accepted`, of a [`DATABASE_MODEL_TYPES`] type:
    /// closable under both proofs if closure is separately confirmed.
    pub accepted_closable: u64,
    /// Current generation, `accepted`, of any other type: always preserved.
    pub accepted_preserved: u64,
    pub committed: u64,
    pub rejected: u64,
    /// Current generation, `closed`, by any authority.
    pub closed: u64,
    /// Of `closed`, those with [`CLOSED_AFTER_PEPPER_LOSS`]: the cumulative
    /// historical closures of every replacement in this generation.
    pub closed_after_loss: u64,
    /// Rows of an earlier creation generation: historical, untouched.
    pub historical: u64,
    /// Every row, of every generation: none of their owner keys can be
    /// reproduced once the pepper is replaced.
    pub total: u64,
    /// Rows with a bound payload fingerprint, of every generation: none can
    /// be compared with re-delivered content again.
    pub fingerprinted: u64,
    /// Page deletion Undo receipts not yet restored or expired.
    pub undo_outstanding: u64,
    /// Native durable operations not settled: independently recoverable
    /// under their own authority, unaffected by the pepper.
    pub native_unsettled: u64,
}

/// The exact closure population (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Population {
    pub digest: [u8; 32],
    /// Rows still `accepted`.
    pub pending: u64,
    /// Rows already closed with [`CLOSED_AFTER_PEPPER_LOSS`].
    pub closed: u64,
}

/// What an authoritative examination established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Examined {
    /// The write-ahead log holds frames (reported only where settling it is
    /// the attempt's own, [`examine`] with `pending_allowed`): nothing of the
    /// database's state was read, only the main file's own logical identity,
    /// a necessary condition that never establishes what the log committed.
    Pending { id: DatabaseId, main: Standing },
    Settled { id: DatabaseId, identity: Standing, generation: String, accounting: Accounting, population: Population },
}

impl Examined {
    /// This invocation's runtime file identity.
    pub fn id(&self) -> DatabaseId {
        match self {
            Examined::Pending { id, .. } | Examined::Settled { id, .. } => *id,
        }
    }

    /// The logical identity's standing: authoritative when settled, the
    /// main file's alone when pending.
    pub fn identity(&self) -> Standing {
        match self {
            Examined::Pending { main, .. } => *main,
            Examined::Settled { identity, .. } => *identity,
        }
    }
}

/// Why the application database is not eligible as it is. Nothing here
/// carries row contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing at the configured path.
    Missing,
    /// Not a regular, single-linked file of the effective user (a symbolic
    /// link, a directory, a hard link or anything else).
    Object,
    /// Not an SQLite database in the application's WAL configuration.
    NotApplication,
    /// The schema is not the application's with the embedded native schema,
    /// or the creation generation is invalid.
    Schema(String),
    /// Access failed: a temporary, permission or storage condition, never
    /// established damage.
    Unavailable(String),
    /// A rollback journal is present: unresolved, never settled here.
    RollbackJournal,
    /// The named journal object is not a regular, single-linked file of the
    /// effective user.
    JournalObject(&'static str),
    /// The write-ahead log holds frames, and settling them is not this
    /// procedure's to do.
    Pending,
    /// Another process holds the database or its shared memory.
    Holder(String),
    /// The database's runtime file identity changed while it was examined or
    /// opened, or within the invocation, or the connection's descriptor is
    /// not the examined object's.
    Changed,
    /// The database does not hold the logical identity the durable intent
    /// binds: another identity, or none.
    Identity,
    /// The value under the logical identity's key is malformed or
    /// contradictory: never treated as an absent identity.
    InvalidIdentity,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Missing => f.write_str("the application database does not exist at the configured path"),
            Refusal::Object => f.write_str("the application database path is not a regular, single-linked file of the installation's user"),
            Refusal::NotApplication => f.write_str("the application database is not an SQLite database in the application's WAL configuration"),
            Refusal::Schema(reason) => write!(f, "the application database schema or creation generation is not eligible: {reason}"),
            Refusal::Unavailable(reason) => write!(f, "the application database could not be read: {reason}"),
            Refusal::RollbackJournal => f.write_str("a rollback journal is present beside the application database: unresolved, and never settled by this procedure"),
            Refusal::JournalObject(object) => write!(f, "the application database's {object} is not a regular, single-linked file of the installation's user"),
            Refusal::Pending => f.write_str("the application database's write-ahead log holds frames: unresolved, and never settled by this procedure to make an installation eligible"),
            Refusal::Holder(reason) => write!(f, "the application database is held: {reason}"),
            Refusal::Changed => f.write_str("the application database's file identity changed while it was examined, opened or used by this invocation"),
            Refusal::Identity => f.write_str("the application database does not hold the logical identity the committed intent binds: it is not that database"),
            Refusal::InvalidIdentity => f.write_str("the application database's logical identity is malformed or contradictory; it is never treated as absent or replaced"),
        }
    }
}

fn unavailable(error: impl std::fmt::Display) -> Refusal {
    Refusal::Unavailable(error.to_string())
}

/// The journal objects' standing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Journal {
    Settled,
    Pending,
}

/// The examined objects: the database's directory, its name, identity and
/// journal standing.
struct Objects<'a> {
    directory: OwnedFd,
    name: &'a OsStr,
    id: DatabaseId,
    journal: Journal,
}

/// A name of the database's directory: the database's own name with
/// `suffix`, NUL-terminated in a fixed buffer (no heap).
struct Name {
    bytes: [u8; 256],
}

impl Name {
    fn new(name: &OsStr, suffix: &str) -> Result<Name, Errno> {
        let (name, suffix) = (name.as_bytes(), suffix.as_bytes());
        let length = name.len() + suffix.len();
        if length > 255 {
            return Err(Errno::NAMETOOLONG);
        }
        if name.contains(&0) {
            return Err(Errno::INVAL);
        }
        let mut bytes = [0u8; 256];
        bytes[..name.len()].copy_from_slice(name);
        bytes[name.len()..length].copy_from_slice(suffix);
        Ok(Name { bytes })
    }

    fn c(&self) -> &CStr {
        // The buffer is NUL-terminated within its 256 bytes by construction.
        CStr::from_bytes_until_nul(&self.bytes).unwrap_or_default()
    }
}

fn entry(directory: &OwnedFd, name: &OsStr, suffix: &str) -> Result<Option<Stat>, Errno> {
    let name = Name::new(name, suffix)?;
    match rustix::fs::statat(directory, name.c(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(errno) => Err(errno),
    }
}

/// A regular, single-linked file of the effective user.
fn owned_regular(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_nlink == 1
        && stat.st_uid == rustix::process::geteuid().as_raw()
}

/// Examines the database's objects (see the module documentation).
fn objects(path: &Path) -> Result<Objects<'_>, Refusal> {
    if path.as_os_str().len() > PATH_LIMIT {
        return Err(unavailable(Errno::NAMETOOLONG));
    }
    let name = path.file_name().ok_or(Refusal::Object)?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let directory = match rustix::fs::open(parent, flags, Mode::empty()) {
        Ok(directory) => directory,
        Err(Errno::NOENT) => return Err(Refusal::Missing),
        Err(errno) => return Err(unavailable(errno)),
    };
    let main = entry(&directory, name, "").map_err(unavailable)?.ok_or(Refusal::Missing)?;
    if !owned_regular(&main) {
        return Err(Refusal::Object);
    }
    match entry(&directory, name, "-journal").map_err(unavailable)? {
        None => {}
        Some(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => return Err(Refusal::RollbackJournal),
        Some(_) => return Err(Refusal::JournalObject("rollback journal")),
    }
    let journal = match entry(&directory, name, "-wal").map_err(unavailable)? {
        None => Journal::Settled,
        Some(stat) if !owned_regular(&stat) => return Err(Refusal::JournalObject("write-ahead log")),
        Some(stat) if stat.st_size == 0 => Journal::Settled,
        Some(_) => Journal::Pending,
    };
    match entry(&directory, name, "-shm").map_err(unavailable)? {
        Some(stat) if !owned_regular(&stat) => return Err(Refusal::JournalObject("shared memory")),
        _ => {}
    }
    Ok(Objects { directory, name, id: DatabaseId::of(&main), journal })
}

/// Opens the main file relative to its directory without following a link,
/// requires the examined identity, and checks its header: an SQLite
/// database in WAL mode. The descriptor is closed before anything else
/// opens the database (it took no lock).
fn header(objects: &Objects<'_>) -> Result<(), Refusal> {
    use std::io::Read as _;
    let name = Name::new(objects.name, "").map_err(unavailable)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(&objects.directory, name.c(), flags, Mode::empty()).map_err(|errno| match errno {
        Errno::NOENT | Errno::LOOP => Refusal::Changed,
        errno => unavailable(errno),
    })?;
    let opened = rustix::fs::fstat(&fd).map_err(unavailable)?;
    if DatabaseId::of(&opened) != objects.id || !owned_regular(&opened) {
        return Err(Refusal::Changed);
    }
    let mut bytes = [0u8; 100];
    let mut file = std::fs::File::from(fd);
    match file.read_exact(&mut bytes) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Refusal::NotApplication),
        Err(error) => return Err(unavailable(error)),
    }
    drop(file);
    if &bytes[..16] != b"SQLite format 3\0" || (bytes[18], bytes[19]) != (2, 2) {
        return Err(Refusal::NotApplication);
    }
    Ok(())
}

/// The objects and header of the database at `path` under `custody`:
/// everything the authoritative access requires before SQLite opens it.
fn authoritative<'a>(path: &'a Path, custody: &dyn Custody) -> Result<Objects<'a>, Refusal> {
    let objects = objects(path)?;
    custody.refuse_holders(path)?;
    header(&objects)?;
    Ok(objects)
}

/// Requires the connection just opened to hold the only descriptor of the
/// process referring to `id`.
fn continuous(custody: &dyn Custody, id: DatabaseId) -> Result<(), Refusal> {
    match custody.descriptors(id) {
        Ok(1) => Ok(()),
        Ok(_) => Err(Refusal::Changed),
        Err(reason) => Err(Refusal::Unavailable(reason)),
    }
}

/// The objects examined again after a read or a session: the same identity,
/// still settled.
fn still_settled(path: &Path, id: DatabaseId) -> Result<(), Refusal> {
    let again = objects(path)?;
    if again.id != id {
        return Err(Refusal::Changed);
    }
    if again.journal != Journal::Settled {
        return Err(Refusal::Pending);
    }
    Ok(())
}

/// The `file:` URI of `path`, read-only and immutable: `%`, `?` and `#` and
/// every byte outside printable ASCII percent-encoded (SQLite decodes the
/// path part), allocated once at its exact size.
fn immutable_uri(path: &Path) -> String {
    const SUFFIX: &str = "?mode=ro&immutable=1";
    let bytes = path.as_os_str().as_bytes();
    let plain = |byte: u8| byte.is_ascii_graphic() && !matches!(byte, b'%' | b'?' | b'#');
    let length = 5 + bytes.iter().map(|&byte| if plain(byte) { 1 } else { 3 }).sum::<usize>() + SUFFIX.len();
    let mut uri = String::with_capacity(length);
    uri.push_str("file:");
    for &byte in bytes {
        if plain(byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0').to_ascii_uppercase());
            uri.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0').to_ascii_uppercase());
        }
    }
    uri.push_str(SUFFIX);
    uri
}

/// Opens the settled database at `path` strictly read-only and immutable
/// (see the module documentation), with the explicit page cache the
/// connection allowance covers.
fn open_immutable(path: &Path) -> Result<Connection, Refusal> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(immutable_uri(path), flags).map_err(unavailable)?;
    let configured = conn
        .pragma_update(None, "cache_size", -2000)
        .and_then(|()| conn.pragma_update(None, "query_only", true));
    if let Err(error) = configured {
        let _ = conn.close();
        return Err(unavailable(error));
    }
    Ok(conn)
}

/// The current creation generation, validated.
fn generation(conn: &Connection) -> Result<String, Refusal> {
    match super::read_generation(conn) {
        Ok(generation) => Ok(generation),
        Err(PersistenceError::GenerationInvalid) => Err(Refusal::Schema("invalid creation generation".to_owned())),
        Err(error) => Err(unavailable(error)),
    }
}

/// Validates the schema and the ledger tables.
fn validated(conn: &Connection) -> Result<(), Refusal> {
    match schema::validate(conn) {
        Ok(_) => {}
        Err(PersistenceError::Sqlite(error)) => return Err(unavailable(error)),
        Err(error) => return Err(Refusal::Schema(error.to_string())),
    }
    for table in LEDGER_TABLES {
        let found: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1", params![table], |row| row.get(0))
            .map_err(unavailable)?;
        if found != 1 {
            return Err(Refusal::Schema(format!("the application table {table} is missing")));
        }
    }
    Ok(())
}

/// Reads the settled database through one immutable connection, held to
/// file-identity continuity, and examines the objects again afterwards.
fn read_settled<T>(path: &Path, id: DatabaseId, custody: &dyn Custody, read: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    let result = read_main(path, id, custody, read)?;
    still_settled(path, id)?;
    Ok(result)
}

/// Reads the main file through one immutable connection, held to
/// file-identity continuity: authoritative only for a settled database (see
/// [`read_settled`]); of a database with a pending log, only the main file's
/// own logical identity is ever read this way.
fn read_main<T>(path: &Path, id: DatabaseId, custody: &dyn Custody, read: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    let conn = open_immutable(path)?;
    let result = (|| {
        validated(&conn)?;
        continuous(custody, id)?;
        read(&conn)
    })();
    let closed = conn.close().map_err(|(_, error)| unavailable(error));
    let result = result?;
    closed?;
    Ok(result)
}

/// The database whose log holds frames, read as the log committed it,
/// through one read-only connection whose checkpoint on close is disabled
/// (see "Pending log" in the module documentation), held to file-identity
/// continuity; afterwards the objects must still be the same file.
fn read_logged<T>(path: &Path, id: DatabaseId, custody: &dyn Custody, read: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(path, flags).map_err(unavailable)?;
    let result = (|| {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true).map_err(unavailable)?;
        conn.pragma_update(None, "cache_size", -2000).map_err(unavailable)?;
        conn.pragma_update(None, "query_only", true).map_err(unavailable)?;
        validated(&conn)?;
        continuous(custody, id)?;
        read(&conn)
    })();
    let closed = conn.close().map_err(|(_, error)| unavailable(error));
    let result = result?;
    closed?;
    if objects(path)?.id != id {
        return Err(Refusal::Changed);
    }
    Ok(result)
}

/// The logical identity's standing as `conn` reads it; malformed or
/// contradictory is refused, never absent.
fn identity_of(conn: &Connection) -> Result<Standing, Refusal> {
    match identity::read(conn) {
        Ok(Ok(standing)) => Ok(standing),
        Ok(Err(identity::Invalid)) => Err(Refusal::InvalidIdentity),
        Err(error) => Err(unavailable(error)),
    }
}

/// Requires `conn` to read exactly the logical identity `expected`.
fn holds(conn: &Connection, expected: DatabaseIdentity) -> Result<(), Refusal> {
    match identity_of(conn)? {
        Standing::Established(found) if found == expected => Ok(()),
        _ => Err(Refusal::Identity),
    }
}

/// Examines the application database at `path` authoritatively and without
/// any change (see the module documentation) at the time `now` (epoch
/// milliseconds). A pending write-ahead log is refused unless
/// `pending_allowed` (the attempt's own interrupted closure may have left
/// it), in which case only the header and the main file's own logical
/// identity are read.
pub fn examine(path: &Path, now: i64, custody: &dyn Custody, pending_allowed: bool) -> Result<Examined, Refusal> {
    let examined = authoritative(path, custody)?;
    let (id, journal) = (examined.id, examined.journal);
    drop(examined);
    if journal == Journal::Pending {
        if !pending_allowed {
            return Err(Refusal::Pending);
        }
        let main = read_main(path, id, custody, identity_of)?;
        if objects(path)?.id != id {
            return Err(Refusal::Changed);
        }
        return Ok(Examined::Pending { id, main });
    }
    read_settled(path, id, custody, |conn| {
        let identity = identity_of(conn)?;
        let generation = generation(conn)?;
        let accounting = accounting(conn, &generation, now).map_err(unavailable)?;
        let population = population(conn, &generation).map_err(unavailable)?;
        Ok(Examined::Settled { id, identity, generation, accounting, population })
    })
}

/// Verifies, authoritatively and without change, that the settled database
/// at `path` is still the file `runtime` this invocation examined, holding
/// the logical identity `identity` and the creation generation `expected`
/// (the final verification before activation when no closure was
/// authorized).
pub fn verify(path: &Path, runtime: DatabaseId, identity: DatabaseIdentity, expected: &str, custody: &dyn Custody) -> Result<(), Refusal> {
    let objects = authoritative(path, custody)?;
    if objects.id != runtime {
        return Err(Refusal::Changed);
    }
    if objects.journal == Journal::Pending {
        return Err(Refusal::Pending);
    }
    drop(objects);
    let found = read_settled(path, runtime, custody, |conn| {
        holds(conn, identity)?;
        generation(conn)
    })?;
    if found != expected {
        return Err(Refusal::Schema("the creation generation is not the bound one".to_owned()));
    }
    Ok(())
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// The aggregate accounting (see the module documentation).
fn accounting(conn: &Connection, generation: &str, now: i64) -> rusqlite::Result<Accounting> {
    let types = types_sql();
    let mut accounting = conn.query_row(
        &format!(
            "SELECT
               COALESCE(SUM(generation = ?1 AND state = 'issued' AND admission_deadline > ?2), 0),
               COALESCE(SUM(generation = ?1 AND state = 'issued' AND admission_deadline <= ?2), 0),
               COALESCE(SUM(generation = ?1 AND state = 'accepted' AND operation_type IN {types}), 0),
               COALESCE(SUM(generation = ?1 AND state = 'accepted' AND operation_type NOT IN {types}), 0),
               COALESCE(SUM(generation = ?1 AND state = 'committed'), 0),
               COALESCE(SUM(generation = ?1 AND state = 'rejected'), 0),
               COALESCE(SUM(generation = ?1 AND state = 'closed'), 0),
               COALESCE(SUM(generation = ?1 AND state = 'closed' AND outcome_code = ?3), 0),
               COALESCE(SUM(generation <> ?1), 0),
               COUNT(*),
               COALESCE(SUM(payload_fingerprint IS NOT NULL), 0)
             FROM creation_operations"
        ),
        params![generation, now, CLOSED_AFTER_PEPPER_LOSS],
        |row| {
            Ok(Accounting {
                issued: count(row.get(0)?),
                issued_expired: count(row.get(1)?),
                accepted_closable: count(row.get(2)?),
                accepted_preserved: count(row.get(3)?),
                committed: count(row.get(4)?),
                rejected: count(row.get(5)?),
                closed: count(row.get(6)?),
                closed_after_loss: count(row.get(7)?),
                historical: count(row.get(8)?),
                total: count(row.get(9)?),
                fingerprinted: count(row.get(10)?),
                undo_outstanding: 0,
                native_unsettled: 0,
            })
        },
    )?;
    accounting.undo_outstanding = count(conn.query_row(
        "SELECT COUNT(*) FROM note_deletion_snapshots WHERE restored_at IS NULL AND expires_at > ?1",
        params![now],
        |row| row.get(0),
    )?);
    accounting.native_unsettled =
        count(conn.query_row("SELECT COUNT(*) FROM native_operations WHERE phase <> 'settled'", [], |row| row.get(0))?);
    Ok(accounting)
}

fn field(hasher: &mut sha2::Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn number(hasher: &mut sha2::Sha256, value: Option<i64>) {
    match value {
        Some(value) => {
            hasher.update([1]);
            hasher.update(value.to_le_bytes());
        }
        None => hasher.update([0]),
    }
}

fn text_of<'r>(row: &'r rusqlite::Row<'_>, index: usize) -> rusqlite::Result<&'r [u8]> {
    row.get_ref(index)?
        .as_str()
        .map(str::as_bytes)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(error)))
}

/// The population digest (see the module documentation), streamed row by
/// row in primary-key order: nothing but the current row is held.
fn population(conn: &Connection, generation: &str) -> rusqlite::Result<Population> {
    #[cfg(test)]
    observe::TRAVERSALS.with(|count| count.set(count.get() + 1));
    let mut hasher = sha2::Sha256::new();
    hasher.update(POPULATION_LABEL);
    field(&mut hasher, generation.as_bytes());
    let mut statement = conn.prepare(&format!(
        "SELECT operation_id, owner_key, operation_type, target_scope, issued_at, admission_deadline,
                accepted_at, fingerprint_version, payload_fingerprint, state
         FROM creation_operations INDEXED BY sqlite_autoindex_creation_operations_1
         WHERE generation = ?1 AND operation_type IN {}
           AND (state = 'accepted' OR (state = 'closed' AND outcome_code = ?2))
         ORDER BY operation_id",
        types_sql()
    ))?;
    let mut rows = statement.query(params![generation, CLOSED_AFTER_PEPPER_LOSS])?;
    let (mut pending, mut closed) = (0u64, 0u64);
    while let Some(row) = rows.next()? {
        for index in 0..4 {
            field(&mut hasher, text_of(row, index)?);
        }
        for index in 4..8 {
            number(&mut hasher, row.get(index)?);
        }
        match row.get_ref(8)? {
            rusqlite::types::ValueRef::Null => hasher.update([0]),
            _ => field(&mut hasher, text_of(row, 8)?),
        }
        if text_of(row, 9)? == b"accepted" { pending += 1 } else { closed += 1 }
    }
    hasher.update((pending + closed).to_le_bytes());
    Ok(Population { digest: hasher.finalize().into(), pending, closed })
}

/// What a durable intent binds for closure, with this invocation's runtime
/// file identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound<'a> {
    /// The committed logical identity.
    pub identity: DatabaseIdentity,
    /// The file this invocation examined: continuity within the invocation,
    /// never a durable condition.
    pub runtime: DatabaseId,
    pub generation: &'a str,
    pub population: [u8; 32],
    /// Rows `accepted` at authorization.
    pub pending: u64,
    /// Rows previously closed with [`CLOSED_AFTER_PEPPER_LOSS`] at
    /// authorization (earlier replacements in this generation).
    pub closed: u64,
}

/// Closure accounting (NAA-WP7-C-C1 N1): the previously closed baseline the
/// intent binds, what the current attempt has closed (across its
/// invocations), what this invocation closed and in how many transactions,
/// and what remains pending. The cumulative historical closures of the
/// population are `baseline + attempt`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub baseline: u64,
    pub attempt: u64,
    pub invocation: u64,
    pub pages: u64,
    pub remaining: u64,
}

/// Why a closure stopped. Nothing here carries row contents.
#[derive(Debug)]
pub enum ClosureError {
    /// The database refused its authoritative access, or is not the bound
    /// one.
    Database(Refusal),
    /// The database's generation is not the bound one.
    Generation,
    /// The population is not the durably bound one, or does not reconcile
    /// with its bound counts.
    Population,
    /// Nothing committed by the failed transaction.
    Failed(PersistenceError),
    /// Whether the page's transaction committed is not known; the
    /// authoritative rows decide on resumption.
    Uncertain(PersistenceError),
    /// The connection's checked closure failed.
    Closure(PersistenceError),
    /// After the checked closure, the database is not settled with its
    /// identity: the closure is not verified and nothing may rely on it.
    Unsettled(Refusal),
    #[cfg(test)]
    Stopped,
}

impl std::fmt::Display for ClosureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClosureError::Database(refusal) => write!(f, "{refusal}"),
            ClosureError::Generation => f.write_str("the application database's creation generation is not the bound one"),
            ClosureError::Population => f.write_str("the closure population is not the one the intent binds"),
            ClosureError::Failed(error) => write!(f, "a closure transaction did not commit: {error}"),
            ClosureError::Uncertain(error) => write!(f, "whether a closure transaction committed is not known: {error}"),
            ClosureError::Closure(error) => write!(f, "the application database connection was not closed: {error}"),
            ClosureError::Unsettled(refusal) => write!(f, "the closure's database settlement was not established: {refusal}"),
            #[cfg(test)]
            ClosureError::Stopped => f.write_str("interrupted between closure pages"),
        }
    }
}

/// The keyset cursor: the operation id of the last row of the last
/// committed page (the ledger's ids are exactly 32 lowercase hex digits,
/// migration 049), or the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor(Option<[u8; 32]>);

impl Cursor {
    fn text(&self) -> &str {
        match &self.0 {
            None => "",
            Some(id) => std::str::from_utf8(id).unwrap_or(""),
        }
    }

    fn parse(text: &str) -> Option<Cursor> {
        let bytes: [u8; 32] = text.as_bytes().try_into().ok()?;
        bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')).then_some(Cursor(Some(bytes)))
    }
}

/// One committed page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Page {
    closed: u64,
    last: Cursor,
}

/// Test-only observation of the sweep: complete traversals, and the
/// selection statement's virtual-machine steps of each page.
#[cfg(test)]
pub(crate) mod observe {
    use std::cell::{Cell, RefCell};
    thread_local! {
        pub(crate) static TRAVERSALS: Cell<u64> = const { Cell::new(0) };
        pub(crate) static PAGE_STEPS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }
    /// Resets and returns nothing; read with [`taken`].
    pub(crate) fn reset() {
        TRAVERSALS.with(|count| count.set(0));
        PAGE_STEPS.with(|steps| steps.borrow_mut().clear());
    }
    pub(crate) fn taken() -> (u64, Vec<i32>) {
        (TRAVERSALS.with(Cell::get), PAGE_STEPS.with(|steps| std::mem::take(&mut *steps.borrow_mut())))
    }
}

/// Test-only interruptions of a closure session, armed per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;
    thread_local! {
        pub(crate) static AFTER_PAGES: Cell<Option<u64>> = const { Cell::new(None) };
        pub(crate) static UNCERTAIN_PAGE: Cell<Option<u64>> = const { Cell::new(None) };
        pub(crate) static RETAIN_READER: Cell<bool> = const { Cell::new(false) };
        pub(crate) static ABORT_AFTER_PAGES: Cell<Option<u64>> = const { Cell::new(None) };
    }
    /// Ends the whole process abruptly after the given number of committed
    /// pages, its writer connection still open, as a crash does: the log
    /// keeps the committed pages, unsettled. Only for a child process.
    pub(crate) fn abort_after(pages: u64) {
        ABORT_AFTER_PAGES.with(|after| after.set(Some(pages)));
    }
    /// Stops the sweep after the given number of committed pages.
    pub(crate) fn arm(pages: u64) {
        AFTER_PAGES.with(|after| after.set(Some(pages)));
    }
    /// Loses the commit confirmation of the page after the given number of
    /// committed pages (it commits; the session observes uncertainty).
    pub(crate) fn uncertain_after(pages: u64) {
        UNCERTAIN_PAGE.with(|page| page.set(Some(pages)));
    }
    /// Keeps a second connection open across the writer's checked closure,
    /// so its log is not checkpointed and removed.
    pub(crate) fn retain_reader() {
        RETAIN_READER.with(|retain| retain.set(true));
    }
}

impl Write<'_> {
    /// One closure page (see the module documentation): the next at most
    /// [`CLOSURE_PAGE`] eligible rows after `cursor` in operation-id order,
    /// selected and closed in this transaction, every statement rechecking
    /// the generation, the state and the type; a page that would not close
    /// exactly what it selected rolls back.
    fn close_page_after_pepper_loss(&self, cursor: Cursor, at: i64) -> Result<Page, PersistenceError> {
        let types = types_sql();
        let mut selection = self.conn.prepare(&format!(
            "SELECT COUNT(*), MAX(operation_id) FROM (
                 SELECT operation_id FROM creation_operations INDEXED BY sqlite_autoindex_creation_operations_1
                 WHERE operation_id > ?1 AND generation = ?2 AND state = 'accepted' AND operation_type IN {types}
                 ORDER BY operation_id LIMIT ?3)"
        ))?;
        let (selected, last): (i64, Option<String>) =
            selection.query_row(params![cursor.text(), self.generation, CLOSURE_PAGE], |row| Ok((row.get(0)?, row.get(1)?)))?;
        #[cfg(test)]
        observe::PAGE_STEPS.with(|steps| steps.borrow_mut().push(selection.get_status(rusqlite::StatementStatus::VmStep)));
        drop(selection);
        let Some(last) = last else {
            return Ok(Page { closed: 0, last: cursor });
        };
        let last = Cursor::parse(&last).ok_or_else(|| PersistenceError::Conflict("an operation id outside the ledger's form".to_owned()))?;
        let closed = self.conn.execute(
            &format!(
                "UPDATE creation_operations INDEXED BY sqlite_autoindex_creation_operations_1
                 SET state = 'closed', resolved_at = MAX(?1, accepted_at), updated_at = MAX(?1, accepted_at, updated_at),
                     outcome_code = ?2
                 WHERE operation_id > ?3 AND operation_id <= ?4
                   AND generation = ?5 AND state = 'accepted' AND operation_type IN {types}"
            ),
            params![at, CLOSED_AFTER_PEPPER_LOSS, cursor.text(), last.text(), self.generation],
        )?;
        if i64::try_from(closed).ok() != Some(selected) {
            return Err(PersistenceError::Conflict("a closure page closed other rows than it selected".to_owned()));
        }
        Ok(Page { closed: closed as u64, last })
    }
}

/// The population read through the writer's own connection, in one read
/// transaction that confirms the store's generation.
fn population_in(store: &Store) -> Result<Population, PersistenceError> {
    store.read(|store| population(&store.conn, &store.generation))?.map_err(PersistenceError::Sqlite)
}

/// Establishes, before any writable access, that the database examined as
/// the file `id` holds the bound logical identity (see "Pending log" in the
/// module documentation): through the settled main file, or, with a pending
/// log, through the main file's own identity and then the log-inclusive
/// state read only, together with the bound creation generation.
fn establish(path: &Path, id: DatabaseId, journal: Journal, bound: &Bound<'_>, custody: &dyn Custody) -> Result<(), ClosureError> {
    let database = ClosureError::Database;
    if journal == Journal::Settled {
        return read_settled(path, id, custody, |conn| holds(conn, bound.identity)).map_err(database);
    }
    read_main(path, id, custody, |conn| holds(conn, bound.identity)).map_err(database)?;
    if objects(path).map_err(database)?.id != id {
        return Err(database(Refusal::Changed));
    }
    let generation = read_logged(path, id, custody, |conn| {
        holds(conn, bound.identity)?;
        generation(conn)
    })
    .map_err(database)?;
    if generation != bound.generation {
        return Err(ClosureError::Generation);
    }
    Ok(())
}

/// Closes the bound population of the database at `path` (see the module
/// documentation) in one writer session, accounting in `tally`. The database
/// must be the file this invocation examined (`bound.runtime`) and hold the
/// bound logical identity, established before the writer opens. A pending
/// write-ahead log is settled by this session only with `own_journal` (the
/// attempt's own interrupted closure may have left it); otherwise it is
/// refused. The connection is closed checked whatever happened.
pub fn close(
    path: &Path,
    bound: &Bound<'_>,
    own_journal: bool,
    custody: &dyn Custody,
    now: impl Fn() -> i64,
    tally: &mut Tally,
) -> Result<(), ClosureError> {
    *tally = Tally { baseline: bound.closed, ..Tally::default() };
    let examined = authoritative(path, custody).map_err(ClosureError::Database)?;
    let (id, journal) = (examined.id, examined.journal);
    drop(examined);
    if id != bound.runtime {
        return Err(ClosureError::Database(Refusal::Changed));
    }
    if journal == Journal::Pending && !own_journal {
        return Err(ClosureError::Database(Refusal::Pending));
    }
    establish(path, id, journal, bound, custody)?;
    let mut store = Store::open_unfollowed(path).map_err(ClosureError::Failed)?;
    // With a pending log, the writer's close checkpoints nothing until its
    // own snapshot has confirmed the identity, generation and population.
    let guarded = journal == Journal::Pending;
    let result = checkpoint_on_close(&store, !guarded)
        .and_then(|()| continuous(custody, bound.runtime).map_err(ClosureError::Database))
        .and_then(|()| sweep(&mut store, bound, guarded, now, tally));
    let retained = retained_reader(path);
    let closure = store.close().map_err(ClosureError::Closure);
    let settled = still_settled(path, bound.runtime).map_err(ClosureError::Unsettled);
    drop(retained);
    result?;
    closure?;
    settled
}

fn checkpoint_on_close(store: &Store, enabled: bool) -> Result<(), ClosureError> {
    store
        .conn
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, !enabled)
        .map(drop)
        .map_err(|error| ClosureError::Failed(PersistenceError::Sqlite(error)))
}

/// The logical identity read through the writer's own connection, in one
/// read transaction that confirms the store's generation.
fn identity_in(store: &Store) -> Result<Standing, ClosureError> {
    match store.read(|store| identity::read(&store.conn)) {
        Ok(Ok(Ok(standing))) => Ok(standing),
        Ok(Ok(Err(identity::Invalid))) => Err(ClosureError::Database(Refusal::InvalidIdentity)),
        Ok(Err(error)) => Err(ClosureError::Failed(PersistenceError::Sqlite(error))),
        Err(PersistenceError::GenerationMismatch | PersistenceError::GenerationInvalid) => Err(ClosureError::Generation),
        Err(error) => Err(ClosureError::Failed(error)),
    }
}

/// The second connection [`stop::retain_reader`] keeps open across the
/// writer's closure; none outside tests.
#[cfg(test)]
fn retained_reader(path: &Path) -> Option<Connection> {
    // The reader must have read: an idle connection holds nothing, and the
    // writer's closure would then checkpoint and remove the log.
    let retained = stop::RETAIN_READER.with(|retain| retain.replace(false)).then(|| Connection::open(path).ok()).flatten()?;
    let _: i64 = retained.query_row("SELECT COUNT(*) FROM creation_operations", [], |row| row.get(0)).ok()?;
    Some(retained)
}

#[cfg(not(test))]
fn retained_reader(_: &Path) -> Option<Connection> {
    None
}

/// The writer's session: the identity, generation and exact population
/// confirmed in its own snapshot before anything is written (then, when
/// `guarded`, its checkpoint on close enabled again), then the pages.
fn sweep(store: &mut Store, bound: &Bound<'_>, guarded: bool, now: impl Fn() -> i64, tally: &mut Tally) -> Result<(), ClosureError> {
    if store.generation() != bound.generation {
        return Err(ClosureError::Generation);
    }
    if identity_in(store)? != Standing::Established(bound.identity) {
        return Err(ClosureError::Database(Refusal::Identity));
    }
    let initial = population_in(store).map_err(ClosureError::Failed)?;
    let total = bound.pending.checked_add(bound.closed).ok_or(ClosureError::Population)?;
    if initial.digest != bound.population || initial.closed < bound.closed || initial.pending.checked_add(initial.closed) != Some(total) {
        return Err(ClosureError::Population);
    }
    if guarded {
        checkpoint_on_close(store, true)?;
    }
    tally.attempt = initial.closed - bound.closed;
    tally.remaining = initial.pending;
    let mut cursor = Cursor(None);
    loop {
        #[cfg(test)]
        if stop::AFTER_PAGES.with(std::cell::Cell::get) == Some(tally.pages) {
            stop::AFTER_PAGES.with(|after| after.set(None));
            return Err(ClosureError::Stopped);
        }
        #[cfg(test)]
        if stop::ABORT_AFTER_PAGES.with(std::cell::Cell::get) == Some(tally.pages) {
            // SAFETY: kill(2) of this process with SIGKILL, which ends it
            // at once (no unwinding, no core dump), as a crash does.
            unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        }
        #[cfg(test)]
        if stop::UNCERTAIN_PAGE.with(std::cell::Cell::get) == Some(tally.pages) {
            stop::UNCERTAIN_PAGE.with(|page| page.set(None));
            store.lose_confirmations(&[true]);
        }
        let at = now();
        match store.attempt(|write| write.close_page_after_pepper_loss(cursor, at)) {
            Attempted::Committed(Page { closed: 0, .. }) => break,
            Attempted::Committed(page) => {
                tally.attempt += page.closed;
                tally.invocation += page.closed;
                tally.remaining = tally.remaining.saturating_sub(page.closed);
                tally.pages += 1;
                cursor = page.last;
            }
            Attempted::NotCommitted(error) => return Err(ClosureError::Failed(error)),
            Attempted::Uncertain(error) => return Err(ClosureError::Uncertain(error)),
        }
    }
    let last = population_in(store).map_err(ClosureError::Failed)?;
    if last.digest != bound.population || last.pending != 0 || last.closed != total {
        return Err(ClosureError::Population);
    }
    tally.attempt = last.closed - bound.closed;
    tally.remaining = 0;
    Ok(())
}

/// What an enrollment wrote, as far as is established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// Certainly nothing.
    Nothing,
    /// The identity is durably committed.
    Committed,
    /// Whether the identity was committed is not established.
    Unknown,
}

/// Why an enrollment did not establish the identity. Nothing here carries
/// row contents.
#[derive(Debug)]
pub enum EnrollmentError {
    /// The database refused its authoritative access, is not the file this
    /// invocation examined, has a pending log, or holds an identity now.
    Database(Refusal),
    Generation,
    /// The database no longer holds the confirmed population.
    Population,
    /// The transaction did not commit.
    Failed(PersistenceError),
    /// The commit's outcome was uncertain, and the authoritative reopening
    /// could not establish it.
    Uncertain(String),
    /// The connection's checked closure failed.
    Closure(PersistenceError),
    /// After the checked closure, the database is not settled on the same
    /// file.
    Unsettled(Refusal),
    /// The reopened database is not exactly the confirmed database holding
    /// the proposed identity.
    Contradicted,
}

impl std::fmt::Display for EnrollmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnrollmentError::Database(refusal) => write!(f, "{refusal}"),
            EnrollmentError::Generation => f.write_str("the application database's creation generation is not the confirmed one"),
            EnrollmentError::Population => f.write_str("the application database no longer holds the confirmed closure population"),
            EnrollmentError::Failed(error) => write!(f, "the identity enrollment did not commit: {error}"),
            EnrollmentError::Uncertain(reason) => write!(f, "whether the identity enrollment committed is not established: {reason}"),
            EnrollmentError::Closure(error) => write!(f, "the application database connection was not closed after the enrollment: {error}"),
            EnrollmentError::Unsettled(refusal) => write!(f, "the enrollment's database settlement was not established: {refusal}"),
            EnrollmentError::Contradicted => f.write_str("the reopened application database is not the confirmed database holding the enrolled identity"),
        }
    }
}

/// A failed enrollment and what it wrote.
#[derive(Debug)]
pub struct EnrollmentFailure {
    pub error: EnrollmentError,
    pub written: Written,
}

/// Test-only enrollment faults, armed per thread.
#[cfg(test)]
pub(crate) mod enrollment_fault {
    use std::cell::Cell;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// The insert commits; its confirmation is lost.
        Lost,
        /// The transaction rolls back; the outcome is reported uncertain.
        RolledBack,
        /// The confirmation is lost and the reopening cannot read the
        /// database: the outcome stays uncertain.
        Unresolved,
    }
    thread_local! {
        pub(crate) static ARMED: Cell<Option<Fault>> = const { Cell::new(None) };
    }
    pub(crate) fn arm(fault: Fault) {
        ARMED.with(|armed| armed.set(Some(fault)));
    }
}

/// Whether two examinations of one database agree on everything a
/// replacement relies on and nothing time makes differ: the creation
/// generation, the exact population and the time-independent accounting.
fn same_standing(a: &Examined, b: &Examined) -> bool {
    match (a, b) {
        (
            Examined::Settled { generation: g, accounting: x, population: p, .. },
            Examined::Settled { generation: h, accounting: y, population: q, .. },
        ) => {
            let fixed = |a: &Accounting| {
                [
                    a.issued + a.issued_expired,
                    a.accepted_closable,
                    a.accepted_preserved,
                    a.committed,
                    a.rejected,
                    a.closed,
                    a.closed_after_loss,
                    a.historical,
                    a.total,
                    a.fingerprinted,
                    a.native_unsettled,
                ]
            };
            g == h && p == q && fixed(x) == fixed(y)
        }
        _ => false,
    }
}

/// Enrolls `proposed` as the logical identity of the confirmed database
/// (see "Enrollment" in the module documentation): `confirmed` is this
/// invocation's settled examination, which found no identity. Returns the
/// authoritative reexamination that establishes exactly `proposed` with the
/// confirmed standing; a failure says what was written.
pub fn enroll(path: &Path, confirmed: &Examined, proposed: DatabaseIdentity, custody: &dyn Custody, now: i64) -> Result<Examined, EnrollmentFailure> {
    let failed = |error, written| EnrollmentFailure { error, written };
    let nothing = |error| EnrollmentFailure { error, written: Written::Nothing };
    let Examined::Settled { id, identity: Standing::Absent, generation, population: confirmed_population, .. } = confirmed else {
        return Err(nothing(EnrollmentError::Contradicted));
    };
    let examined = authoritative(path, custody).map_err(|refusal| nothing(EnrollmentError::Database(refusal)))?;
    let (runtime, journal) = (examined.id, examined.journal);
    drop(examined);
    if runtime != *id {
        return Err(nothing(EnrollmentError::Database(Refusal::Changed)));
    }
    if journal == Journal::Pending {
        return Err(nothing(EnrollmentError::Database(Refusal::Pending)));
    }
    #[cfg(test)]
    let fault = enrollment_fault::ARMED.with(std::cell::Cell::take);
    let mut store = Store::open_unfollowed(path).map_err(|error| nothing(EnrollmentError::Failed(error)))?;
    /// Why the transaction wrote nothing although it committed.
    enum Mismatch {
        Population,
        Present,
    }
    let attempted = (|| {
        continuous(custody, runtime).map_err(|refusal| nothing(EnrollmentError::Database(refusal)))?;
        if store.generation() != generation {
            return Err(nothing(EnrollmentError::Generation));
        }
        #[cfg(test)]
        if matches!(fault, Some(enrollment_fault::Fault::Lost | enrollment_fault::Fault::Unresolved)) {
            store.lose_confirmations(&[true]);
        }
        let attempted = store.attempt(|write| {
            if population(write.conn, write.generation)? != *confirmed_population {
                return Ok(Err(Mismatch::Population));
            }
            if identity::read(write.conn)? != Ok(Standing::Absent) {
                return Ok(Err(Mismatch::Present));
            }
            write.enroll_identity(proposed)?;
            #[cfg(test)]
            if fault == Some(enrollment_fault::Fault::RolledBack) {
                return Err(PersistenceError::Conflict("rolled back by the test".to_owned()));
            }
            Ok(Ok(()))
        });
        #[cfg(test)]
        let attempted = match (fault, attempted) {
            (Some(enrollment_fault::Fault::RolledBack), Attempted::NotCommitted(error)) => Attempted::Uncertain(error),
            (_, attempted) => attempted,
        };
        match attempted {
            Attempted::Committed(Ok(())) => Ok(Written::Committed),
            Attempted::Committed(Err(Mismatch::Population)) => Err(nothing(EnrollmentError::Population)),
            Attempted::Committed(Err(Mismatch::Present)) => Err(nothing(EnrollmentError::Database(Refusal::Changed))),
            Attempted::NotCommitted(error) => Err(nothing(EnrollmentError::Failed(error))),
            Attempted::Uncertain(_) => Ok(Written::Unknown),
        }
    })();
    let closure = store.close();
    let written = attempted.as_ref().map_or(Written::Nothing, |written| *written);
    if let Err(error) = closure {
        return Err(match attempted {
            Err(failure) => failure,
            Ok(written) => failed(EnrollmentError::Closure(error), written),
        });
    }
    attempted?;
    still_settled(path, runtime).map_err(|refusal| failed(EnrollmentError::Unsettled(refusal), written))?;
    // The authoritative reopening establishes what was committed.
    #[cfg(test)]
    if fault == Some(enrollment_fault::Fault::Unresolved) {
        return Err(failed(EnrollmentError::Uncertain("the reopening was withheld by the test".to_owned()), written));
    }
    let reopened = match examine(path, now, custody, false) {
        Ok(reopened) => reopened,
        Err(refusal) if written == Written::Unknown => return Err(failed(EnrollmentError::Uncertain(refusal.to_string()), written)),
        Err(refusal) => return Err(failed(EnrollmentError::Unsettled(refusal), written)),
    };
    let standing = same_standing(confirmed, &reopened) && reopened.id() == runtime;
    match (reopened.identity(), written) {
        (Standing::Established(found), _) if found == proposed && standing => Ok(reopened),
        (Standing::Established(found), _) if found == proposed => Err(failed(EnrollmentError::Contradicted, Written::Committed)),
        (Standing::Absent, Written::Unknown) => Err(nothing(EnrollmentError::Failed(PersistenceError::Conflict(
            "the uncertain enrollment is established as not committed".to_owned(),
        )))),
        (_, written) => Err(failed(EnrollmentError::Contradicted, written)),
    }
}

#[cfg(test)]
mod tests;
