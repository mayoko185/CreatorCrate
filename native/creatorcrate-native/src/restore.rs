//! Native application database Restore and adoption (DBF-L4 WP4;
//! L4-WP4-D01 Option A with MS-WP4-D01-R1 to R8): the permanent owner of
//! replacing the connected composition's application database with a
//! selected managed Backup and adopting it. The Node.js web application is
//! its first client: one Settings request drives the operations below as
//! `database_backup` jobs (`crate::backup::KIND`, under its grant and the
//! request's own authorization and CSRF evidence), one after another.
//!
//! **Preparation (`restore_prepare`; sequence steps 1 to 8).** Private and
//! reversible (L4-R1): the installation keeps serving meanwhile. The selected
//! name must be of the managed shape; the file is opened once, without
//! following a link, as a regular file that is not the live database, and
//! that open descriptor is the selected source from then on: it is copied,
//! in bounded steps, into a private directory beside the application
//! database (`.creatorcrate-restore-<random>`, owner-only), so a concurrent
//! deletion, pruning or publication of the managed directory never changes
//! what is restored, and the selected Backup is never opened for writing.
//! The copy is then validated exactly as a listed Backup is
//! (`crate::backup::check`: integrity, the initial migration, no newer
//! history), its logical identity examined without change (a malformed one
//! refuses the Restore here, MS-WP4-D01-R3), migrated by the native
//! initializer, and given the four Restore transactions
//! ([`transform`]): the generated-image publication reset, release
//! notifications saved disabled with their unsent work cancelled, note
//! deletion Undo removed and the creation generation rotated to a fresh value
//! distinct from both the Backup's and the live database's
//! (MS-WP4-D01-R4/R6). In the same transaction, after the comparison and
//! before that rotation, the Backup's legacy recovery records are adopted
//! where the composition takes them over
//! (`recovery::legacy::adoption::adopt_staged`), so they keep the generation
//! they were written in; the generation of any that stay legacy is recorded
//! beside them (`persistence::legacy::SOURCES_KEY`), whether or not it does,
//! so no later adoption takes them for the restored database's own. The stage carries the Backup's logical identity
//! unchanged, or its absence (L4-WP4-D01 Option A): nothing here enrolls,
//! overwrites or regenerates it. It is bound to the reserved workspace
//! (scenario F's staged-only token transfer, or a matching token) and its
//! native operation records compared with the live database's, which is
//! attached read-only to the stage's own connection so both are walked in
//! step, never held in memory. The heavy steps wait, holding no worker, for
//! one unit of the staged validation eligibility (L4-WP3-D03). The verified
//! stage is completely checkpointed, converted to the rollback journal, closed
//! and confirmed standalone (no sidecar) and synchronized; the authority holds
//! it, one at a time, with a reservation of its record split from the job's.
//!
//! **Ownership of a preparation.** One preparation at a time owns the
//! authority: it claims it under the authority's lock when its job begins,
//! before it reserves or waits for anything, and the claim becomes its held
//! preparation once it is prepared. A competing preparation is refused
//! (`busy`) without reserving anything or creating a stage, so no two
//! preparations ever hold capacity while waiting for what the other holds.
//! The claim ends with its job, however it ends (refusal, failure, stop,
//! retirement or the job dropped), after its stage and reservations are
//! released, and never releases a later preparation's claim. A preparation
//! in progress is observed as `preparing`, with no reference: it is not
//! reversible material and nothing discards it.
//!
//! A held preparation is reversible: nothing of the live database is in it.
//! It is discarded (`restore_discard`) only as
//! the one preparation it names: by its token, or, for one whose token or
//! reply was lost, by the recovery reference an observation
//! (`restore_observe`) reported for it. A reference is a one-way digest of
//! the token: it identifies that preparation and nothing else, and it never
//! authorizes an installation. Every discard, observation, installation and
//! preparation establishment decides under the authority's one lock, so a
//! discard removes the preparation it names only while that preparation is
//! held idle, never one held after it: a delayed or repeated discard of a
//! preparation that is gone leaves any later preparation alone. Nothing is
//! discarded while an admitted installation owns it, or once anything was
//! installed, recovered or left uncertain. A pre-replacement refusal of its
//! installation discards it at once. A discarded preparation's token never
//! authorizes anything again. The last concluded token is remembered (inline,
//! fixed size), so a repeated settlement or discard of it, by its token or its
//! reference, is answered with its outcome.
//!
//! **Installation (`restore_install`; steps 9 to 18).** Only after its client
//! retired its own database connection. In one acquisition of the job
//! table's lock the Restore confirms that it is the session's only queued or
//! running job and excludes every new admission (`Engine::exclude_alone`);
//! otherwise it is refused, changing nothing (`conflict`). The session's own
//! background work (`jobs`, "Background entry") is no reason to refuse: a
//! preparation and an installation first ask it to stop and wait for its next
//! safe boundary, briefly and holding no worker, and none is entered while a
//! Restore is held ([`Authority::while_idle`]), so neither the records a
//! preparation compared nor the database change under it. It is refused
//! likewise while any descriptor of the frontend's process group refers to
//! the database, its WAL or its shared memory, or while the workspace is not
//! compatible now that physical issue has stopped (step 11). The read service
//! and the write owner then close their connections and end, awaited in short
//! bounded slices until the drain of the closure's retirement bound (RET-01:
//! its own budget from the installation's start, never renewed, or the
//! session's retirement if that is earlier). Closure counts only once
//! confirmed (every reader joined and closed cleanly, the write owner ended
//! with its store closed, and no descriptor of this process or of the
//! frontend's group refers to the database files; a remaining or
//! unexaminable descriptor refuses the replacement and the original is
//! reopened, nothing having moved). Host retirement is observed before the
//! first irreversible move: once it has begun, nothing is moved. The original
//! database and its sidecars are moved into the Restore directory as one
//! recoverable set, the stage is renamed into place, and the result is
//! reopened without creation and verified before the write owner and the
//! read service are started on it. A verification failure retires the
//! candidate, moves the original back and reopens it ("recovered").
//! Anything that cannot be confirmed leaves the composition excluded and
//! reports "unavailable": no closed or partial graph is ever reported ready.
//!
//! **Adoption and settlement (`restore_settle`; steps 19 to 22).** An
//! installed or recovered database is served natively, but new work stays
//! excluded until its client has adopted it: only Backup jobs are admitted,
//! and each refuses at its start anything but this Restore's settlement,
//! which names the token and the generation the client adopted; reads stay
//! refused. Settlement removes the retained original (after an adopted
//! installation), the set-aside candidate (after a recovery) or the unused
//! stage, and ends the exclusion. Until then the material stays protected,
//! and the connected startup refuses an installation that holds an unsettled
//! Restore's original or candidate ([`examine_material`]), also when its
//! directory cannot be examined; nothing infers ownership from such names,
//! and nothing recovers automatically.
//!
//! **Authentication.** The authentication database is never read, replaced,
//! rolled back or merged here; session invalidation stays the client's
//! best-effort use of the authentication owner's global invalidation.

pub(crate) mod transform;

#[cfg(test)]
mod tests;

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::jobs::{Class, Completion, Continuation, Engine, Execution, Identity, Need, Next, Reservation, Resource, Retained, Retirement, Wait};
use crate::persistence::records::Write;
use crate::persistence::{GENERATION_KEY, PersistenceError, StopSignal, Store, WORKSPACE_TOKEN_KEY};
use crate::reads::Reads;
use crate::recovery::job::Composition;
use crate::recovery::legacy::adoption::{self, LegacyAdoption};
use crate::specification::json::{self as spec, Node};

use transform::workspace::{self, Binding, Incompatible};

/// The Backup job operations that are Restore's.
pub const OPERATIONS: [&str; 5] = ["restore_prepare", "restore_install", "restore_settle", "restore_discard", "restore_observe"];
/// The Restore directories beside the application database: never of the
/// managed Backup shape, so never listed, selected, deleted or pruned.
pub const DIRECTORY_PREFIX: &str = ".creatorcrate-restore-";
const STAGE: &str = "stage.sqlite";
const ORIGINAL: &str = "original.sqlite";
const CANDIDATE: &str = "candidate.sqlite";
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
/// Bytes one copy step moves (by the kernel, through `std::io::copy`).
pub const COPY_BYTES_PER_STEP: u64 = 64 << 20;
const MAX_DETAIL_BYTES: usize = 512;
/// The longest time zone name a client may name for the release
/// notification transformation.
pub const MAX_ZONE_BYTES: usize = crate::persistence::notifications::schedule::MAX_ZONE_BYTES;
/// A token's hexadecimal length (16 random bytes).
const TOKEN_LEN: usize = 32;
/// A recovery reference's length in bytes (32 hexadecimal digits).
const REFERENCE_BYTES: usize = 16;
/// Separates a recovery reference's digest from every other use of a token.
const REFERENCE_DOMAIN: &[u8] = b"creatorcrate.restore.reference.v1\0";
/// The longest a closure step blocks its worker for the services to end
/// before it looks at the session's retirement again.
const CLOSING_SLICE: Duration = Duration::from_millis(20);

// The adoption of the stage's legacy records follows the comparison of its
// native ones in the same step, within the coverage reserved for that: what
// it holds itself, and the one legacy and the one native record SQLite loads
// for it (each legacy path and metadata at its bound, stored twice).
const _: () = assert!(adoption::WORKING_BYTES + 4 * (3 * 4096 + 2 * 2048) <= workspace::COMPARISON_BYTES);

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 { 0 } else { bytes as u64 + crate::specification::ALLOCATION_OVERHEAD }
}

fn bounded(text: impl std::fmt::Display) -> String {
    let mut text = text.to_string();
    if text.len() > MAX_DETAIL_BYTES {
        let mut end = MAX_DETAIL_BYTES - 3;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The recovery reference of the preparation whose token is `token`: the
/// leading bytes of a domain-separated SHA-256 digest of the token. It names
/// that preparation alone, and the token cannot be derived from it.
fn reference_of(token: &[u8]) -> [u8; REFERENCE_BYTES] {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::new().chain_update(REFERENCE_DOMAIN).chain_update(token).finalize();
    let mut reference = [0u8; REFERENCE_BYTES];
    reference.copy_from_slice(&digest[..REFERENCE_BYTES]);
    reference
}

/// A recovery reference as an observation reports it (lowercase
/// hexadecimal), decoded; `None` for anything else.
fn parse_reference(text: &str) -> Option<[u8; REFERENCE_BYTES]> {
    let bytes = text.as_bytes();
    if bytes.len() != 2 * REFERENCE_BYTES {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut reference = [0u8; REFERENCE_BYTES];
    for (index, pair) in bytes.chunks_exact(2).enumerate() {
        reference[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(reference)
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut random = vec![0u8; bytes];
    rustix::rand::getrandom(&mut random, rustix::rand::GetRandomFlags::empty()).map_err(io::Error::from)?;
    Ok(hex(&random))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn now_iso() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX));
    crate::authentication::service::iso_timestamp(ms).unwrap_or_default()
}

/// Whether `error` means that what was examined no longer exists: a file or
/// descriptor removed, or a process that ended, meanwhile.
fn gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// Which of `objects` the descriptor table at `fd_dir` (`/proc/<pid>/fd`)
/// refers to: `Ok(true)` if any. A process that ended, or a descriptor
/// closed, while it is read refers to nothing; any other failure to examine
/// a descriptor establishes nothing and is returned, never taken for closure.
fn table_refers(fd_dir: &Path, objects: &[(u64, u64)]) -> io::Result<bool> {
    let entries = match fs::read_dir(fd_dir) {
        Ok(entries) => entries,
        Err(e) if gone(&e) => return Ok(false),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if gone(&e) => return Ok(false),
            Err(e) => return Err(e),
        };
        // The magic link is followed to the open file itself, deleted or
        // not; a socket's, pipe's or anonymous inode's is examined too.
        match fs::metadata(entry.path()) {
            Ok(metadata) if objects.contains(&(metadata.dev(), metadata.ino())) => return Ok(true),
            Ok(_) => {}
            Err(e) if gone(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// Whether any process of the process group `group` holds a descriptor of
/// `objects` (`Ok(true)`), as its descriptor tables show now.
fn group_refers(group: libc::pid_t, objects: &[(u64, u64)]) -> io::Result<bool> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<libc::pid_t>().ok()) else { continue };
        let stat = match fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(e) if gone(&e) => continue,
            Err(e) => return Err(e),
        };
        // After the command's closing parenthesis: state, ppid, pgrp.
        let Some(after) = stat.rfind(')').map(|at| &stat[at + 1..]) else { continue };
        let pgrp = after.split_whitespace().nth(2).and_then(|field| field.parse::<libc::pid_t>().ok());
        if pgrp == Some(group) && table_refers(&PathBuf::from(format!("/proc/{pid}/fd")), objects)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The device and inode of the database file and of each sidecar that
/// exists now. A file that cannot be examined fails the whole examination.
fn database_objects(database: &Path) -> io::Result<Vec<(u64, u64)>> {
    let mut objects = Vec::with_capacity(1 + SIDECARS.len());
    for path in std::iter::once(database.to_owned()).chain(SIDECARS.iter().map(|suffix| with_suffix(database, suffix))) {
        match fs::symlink_metadata(&path) {
            Ok(metadata) => objects.push((metadata.dev(), metadata.ino())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(objects)
}

/// The prepared stage the authority holds until its installation.
struct Prepared {
    token: String,
    directory: PathBuf,
    filename: String,
    /// The fresh generation of the stage.
    generation: String,
    /// The carried logical identity (`None`: carried absent).
    identity: Option<String>,
    binding: Binding,
    /// Covers this record while the authority holds it
    /// ([`Restoring::retained_bytes`]).
    retained: Reservation,
}

/// An installed or recovered database served natively whose client has not
/// settled its adoption.
struct Adopting {
    token: String,
    /// The Restore directory with the retained original, the set-aside
    /// candidate or the unused stage.
    directory: PathBuf,
    /// The generation the composition serves and the client must adopt.
    generation: String,
    /// Covers this record until settlement; held, never read.
    _retained: Reservation,
}

/// What the authority holds between the operations of one Restore.
enum Held {
    Empty,
    /// A preparation in progress owns the authority under `claim`, from
    /// before its first reservation until it holds its prepared stage
    /// ([`Held::Prepared`]) or ends. It has no token yet, so nothing names it
    /// for an installation, settlement or discard.
    Preparing { claim: u64 },
    Prepared(Prepared),
    /// An admitted installation owns the preparation of this reference.
    Installing { reference: [u8; REFERENCE_BYTES] },
    Adopting(Adopting),
    /// The composition could not be confirmed serving any database: it
    /// stays excluded until the process ends.
    Unavailable,
}

/// The token of the last Restore that ended its ownership, and how.
#[derive(Clone, Copy)]
struct Concluded {
    token: [u8; TOKEN_LEN],
    outcome: &'static str,
}

impl Concluded {
    fn new(token: &str, outcome: &'static str) -> Option<Concluded> {
        let token: [u8; TOKEN_LEN] = token.as_bytes().try_into().ok()?;
        Some(Concluded { token, outcome })
    }

    fn of(slot: &Slot, token: &str) -> Option<&'static str> {
        slot.concluded.filter(|concluded| concluded.token.as_slice() == token.as_bytes()).map(|concluded| concluded.outcome)
    }

    /// How the last concluded preparation ended, if it is the one `target`
    /// names.
    fn named(slot: &Slot, target: &Target) -> Option<&'static str> {
        slot.concluded.filter(|concluded| target.names(&concluded.token)).map(|concluded| concluded.outcome)
    }
}

/// The one preparation a discard names.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// Its token, held by the client that prepared it.
    Token(String),
    /// The recovery reference an observation reported for it, for a client
    /// whose token or reply was lost.
    Reference([u8; REFERENCE_BYTES]),
}

impl Target {
    /// Whether this names the preparation of `token`.
    fn names(&self, token: &[u8]) -> bool {
        match self {
            Target::Token(named) => named.as_bytes() == token,
            Target::Reference(reference) => *reference == reference_of(token),
        }
    }

    fn reference(&self) -> [u8; REFERENCE_BYTES] {
        match self {
            Target::Token(token) => reference_of(token.as_bytes()),
            Target::Reference(reference) => *reference,
        }
    }
}

struct Slot {
    held: Held,
    concluded: Option<Concluded>,
    /// The last preparation claim issued: each claim is distinct, so an
    /// operation that ended can never release a later preparation's.
    claims: u64,
}

/// The Restore authority of one connected composition
/// ([`Composition::with_restoration`]).
pub struct Authority {
    database: PathBuf,
    /// The migration directory of the native initializer; without one the
    /// composition cannot Restore.
    migrations: Option<PathBuf>,
    /// The session's engine, never kept alive by the authority.
    engine: OnceLock<Weak<Engine>>,
    reads: OnceLock<Arc<Reads>>,
    slot: Mutex<Slot>,
    /// The frontend's process group, if the composition launched one.
    frontend: OnceLock<libc::pid_t>,
}

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authority").field("database", &self.database).finish_non_exhaustive()
    }
}

impl Authority {
    pub fn new(database: &Path, migrations: Option<&Path>) -> Authority {
        Authority {
            database: database.to_owned(),
            migrations: migrations.map(Path::to_owned),
            engine: OnceLock::new(),
            reads: OnceLock::new(),
            slot: Mutex::new(Slot { held: Held::Empty, concluded: None, claims: 0 }),
            frontend: OnceLock::new(),
        }
    }

    /// Gives the authority the session's read service, which an
    /// installation retires and restarts.
    pub(crate) fn attach_reads(&self, reads: Arc<Reads>) {
        let _ = self.reads.set(reads);
    }

    /// Gives the authority the session's engine, whose write owner an
    /// installation retires and restarts. Held weakly: the composition's
    /// release requires it to own the engine alone.
    pub(crate) fn attach_engine(&self, engine: &Arc<Engine>) {
        let _ = self.engine.set(Arc::downgrade(engine));
    }

    pub(crate) fn engine(&self) -> Option<Arc<Engine>> {
        self.engine.get()?.upgrade()
    }

    /// Names the frontend's process group, whose descriptors an
    /// installation confirms closed.
    pub(crate) fn attach_frontend(&self, group: libc::pid_t) {
        let _ = self.frontend.set(group);
    }

    /// Whether a Restore is installing, awaiting its adoption's settlement
    /// or unconfirmed: work other than its settlement is refused.
    pub fn excluding(&self) -> bool {
        matches!(self.slot().held, Held::Installing { .. } | Held::Adopting(_) | Held::Unavailable)
    }

    /// Runs `enter` while no Restore is prepared, preparing, installing or
    /// awaiting its adoption's settlement, decided and run under the
    /// authority's lock, so none begins between the two; `None` where one is.
    /// `enter` takes no lock of the authority.
    pub(crate) fn while_idle<R>(&self, enter: impl FnOnce() -> R) -> Option<R> {
        let slot = self.slot();
        matches!(slot.held, Held::Empty).then(enter)
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Claims the authority for one preparation in progress, if it holds
    /// nothing: the claim, or the refusal a competing preparation receives.
    /// Decided under the authority's one lock, so of two preparations only
    /// one ever owns it, and the other has reserved nothing.
    fn claim_preparation(&self) -> Result<u64, (&'static str, &'static str)> {
        let mut slot = self.slot();
        match slot.held {
            Held::Empty => {
                slot.claims = slot.claims.wrapping_add(1).max(1);
                let claim = slot.claims;
                slot.held = Held::Preparing { claim };
                Ok(claim)
            }
            // Reversible: its client discards it by its token, or, having
            // observed it, by its recovery reference.
            Held::Prepared(_) => Err(("preparation_held", "another Restore's reversible preparation is held")),
            Held::Preparing { .. } => Err(("busy", "another Restore's preparation is in progress")),
            _ => Err(("busy", "another Restore holds the authority")),
        }
    }

    /// Whether the preparation in progress under `claim` owns the authority.
    fn owns_preparation(&self, claim: u64) -> bool {
        matches!(self.slot().held, Held::Preparing { claim: owner } if claim != 0 && owner == claim)
    }

    /// Ends the ownership of the preparation in progress under `claim`, if
    /// it still owns the authority; anything else, a later preparation's
    /// claim included, stays as it is.
    fn release_preparation(&self, claim: u64) {
        let mut slot = self.slot();
        if matches!(slot.held, Held::Preparing { claim: owner } if claim != 0 && owner == claim) {
            slot.held = Held::Empty;
        }
    }

    fn parent(&self) -> &Path {
        self.database.parent().unwrap_or_else(|| Path::new("/"))
    }

    /// Creates a fresh owner-only Restore directory beside the database.
    fn create_directory(&self) -> io::Result<PathBuf> {
        let mut last = io::Error::other("no Restore directory name was tried");
        for _ in 0..8 {
            let path = self.parent().join(format!("{DIRECTORY_PREFIX}{}", random_hex(8)?));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
}

impl Drop for Authority {
    /// A prepared stage this process created and never installed is removed
    /// with the process's authority: nothing of the live database is in it.
    fn drop(&mut self) {
        let slot = self.slot.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Held::Prepared(prepared) = std::mem::replace(&mut slot.held, Held::Empty) {
            let _ = fs::remove_dir_all(prepared.directory);
        }
    }
}

/// Unsettled Restore material beside a database, found at startup.
#[derive(Debug, PartialEq, Eq)]
pub struct Material {
    pub directory: PathBuf,
    pub original: bool,
    pub candidate: bool,
    pub database_present: bool,
}

/// Whether `path` exists: only a confirmed absence is `false`; a path that
/// cannot be examined fails.
fn present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io::Error::new(e.kind(), format!("{} cannot be examined: {e}", path.display()))),
    }
}

/// Examines the database's directory for the material of an unsettled
/// Restore: a Restore directory that holds a retained original or a
/// set-aside candidate. A directory with only an unused stage leaves the
/// live database as it was and is reported as residue. A directory or file
/// that cannot be examined fails the examination: it is never taken for
/// residue. Nothing is opened, moved or removed.
pub fn examine_material(database: &Path) -> io::Result<(Vec<Material>, Vec<PathBuf>)> {
    let parent = database.parent().unwrap_or_else(|| Path::new("/"));
    let mut unsettled = Vec::new();
    let mut residue = Vec::new();
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((unsettled, residue)),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().as_bytes().starts_with(DIRECTORY_PREFIX.as_bytes()) {
            continue;
        }
        let directory = entry.path();
        let (original, candidate) = (present(&directory.join(ORIGINAL))?, present(&directory.join(CANDIDATE))?);
        if original || candidate {
            unsettled.push(Material { directory, original, candidate, database_present: present(database)? });
        } else {
            residue.push(directory);
        }
    }
    Ok((unsettled, residue))
}

/// The startup refusal line of unsettled Restore material, describing what
/// is known of the installation's state.
pub fn material_refusal(material: &Material) -> String {
    let state = match (material.database_present, material.original, material.candidate) {
        (false, true, _) => "the application database is absent and the original is retained in it: the original was retired and the replacement not installed",
        (true, true, false) => "the original is retained in it beside an application database that may be the installed replacement, not confirmed adopted",
        (true, false, true) => "a candidate that failed verification is set aside in it; the application database is the recovered original",
        (true, true, true) => "both the original and a candidate are in it: the installation's state is uncertain",
        _ => "the installation's state is uncertain",
    };
    format!(
        "an interrupted or unsettled database Restore holds {}: {state}; startup never selects, repairs or removes Restore material: resolve it as the deployment guide describes, then start again",
        material.directory.display()
    )
}

/// One Restore operation, validated from its specification.
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    /// `time_zone`: the zone name the client's release notification
    /// schedules are fingerprinted under, if it names one.
    Prepare { filename: String, time_zone: Option<String> },
    Install { token: String },
    /// `generation`: the generation the client adopted.
    Settle { token: String, generation: Option<String> },
    /// The one reversible preparation `target` names.
    Discard { target: Target },
    /// Which preparation the authority holds, and for a reversible one its
    /// recovery reference; never its token.
    Observe,
}

impl Request {
    pub fn name(&self) -> &'static str {
        match self {
            Request::Prepare { .. } => OPERATIONS[0],
            Request::Install { .. } => OPERATIONS[1],
            Request::Settle { .. } => OPERATIONS[2],
            Request::Discard { .. } => OPERATIONS[3],
            Request::Observe => OPERATIONS[4],
        }
    }

    /// `Some` if the specification names a Restore operation, with its
    /// validation: `{ "operation": "restore_prepare", "filename",
    /// "time_zone"? }`, `restore_install` with the prepared `token`,
    /// `restore_settle` with the `token` and the adopted `generation`,
    /// `restore_discard` with exactly one of the preparation's `token` and
    /// its observed `reference`, or `restore_observe`.
    pub fn parse(bytes: &[u8]) -> Option<Result<Request, String>> {
        if spec::validate(bytes, &|| false).is_err() {
            return None;
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return None;
        }
        let [operation, filename, token, generation, time_zone, reference] =
            root.fields(["operation", "filename", "token", "generation", "time_zone", "reference"]);
        let operation = operation.filter(Node::is_string).and_then(|node| node.string())?;
        if !OPERATIONS.contains(&operation.as_str()) {
            return None;
        }
        let text = |node: Option<Node<'_>>, name: &str| {
            node.filter(Node::is_string).and_then(|node| node.string()).ok_or_else(|| format!("\"{name}\" must be a string"))
        };
        let optional = |node: Option<Node<'_>>, name: &str| match node {
            None => Ok(None),
            Some(node) if node.value().is_null() => Ok(None),
            node => text(node, name).map(Some),
        };
        Some(match operation.as_str() {
            "restore_prepare" => text(filename, "filename").and_then(|filename| {
                let time_zone = optional(time_zone, "time_zone")?;
                if time_zone.as_ref().is_some_and(|zone| zone.is_empty() || zone.len() > MAX_ZONE_BYTES) {
                    return Err(format!("\"time_zone\" must be 1 to {MAX_ZONE_BYTES} bytes"));
                }
                Ok(Request::Prepare { filename, time_zone })
            }),
            "restore_install" => text(token, "token").map(|token| Request::Install { token }),
            "restore_settle" => {
                text(token, "token").and_then(|token| Ok(Request::Settle { token, generation: optional(generation, "generation")? }))
            }
            "restore_discard" => (|| {
                // Never whatever happens to be held: one named preparation.
                match (optional(token, "token")?, optional(reference, "reference")?) {
                    (Some(token), None) => Ok(Request::Discard { target: Target::Token(token) }),
                    (None, Some(reference)) => parse_reference(&reference)
                        .map(|reference| Request::Discard { target: Target::Reference(reference) })
                        .ok_or_else(|| "\"reference\" must be a recovery reference a Restore observation reported".to_owned()),
                    _ => Err("a Restore discard names exactly one of its preparation's \"token\" and observed \"reference\"".to_owned()),
                }
            })(),
            _ => Ok(Request::Observe),
        })
    }
}

/// What a Restore operation established, retained as its job's result.
#[derive(Debug)]
pub struct RestoreOutcome {
    pub operation: &'static str,
    /// prepare: `prepared`, `invalid`, `refused`, `failed` or `stopped`;
    /// install: `installed`, `refused` (nothing replaced; the composition
    /// serving the original), `recovered` (the original reopened),
    /// `unavailable` or `stopped`; settle: `settled`, `incomplete` or
    /// `refused`; discard: `discarded` or `refused` (a discard named
    /// again after its preparation was settled answers `settled`); observe:
    /// `observed`.
    pub outcome: &'static str,
    pub refusal: Option<&'static str>,
    pub stage: Option<&'static str>,
    pub detail: Option<String>,
    pub errors: Vec<&'static str>,
    pub filename: Option<String>,
    pub token: Option<String>,
    /// A reversible preparation's recovery reference: the one observed, or
    /// the one a discard named.
    pub reference: Option<String>,
    /// observe: what the authority holds (`none`, `preparing`, `prepared`,
    /// `installing`, `adopting` or `unavailable`).
    pub held: Option<&'static str>,
    /// The generation the composition serves at the operation's end.
    pub generation: Option<String>,
    /// `carried` or `absent` (L4-WP4-D01 Option A).
    pub identity: Option<&'static str>,
    pub binding: Option<&'static str>,
    pub notifications: Option<(bool, usize)>,
    pub warnings: Vec<&'static str>,
}

impl RestoreOutcome {
    fn new(operation: &'static str) -> RestoreOutcome {
        RestoreOutcome {
            operation,
            outcome: "failed",
            refusal: None,
            stage: None,
            detail: None,
            errors: Vec::new(),
            filename: None,
            token: None,
            reference: None,
            held: None,
            generation: None,
            identity: None,
            binding: None,
            notifications: None,
            warnings: Vec::with_capacity(4),
        }
    }

    fn definite(&self) -> bool {
        matches!(self.outcome, "prepared" | "installed" | "settled" | "discarded" | "refused" | "invalid" | "recovered" | "observed")
    }

    fn refuse(&mut self, refusal: &'static str, detail: impl std::fmt::Display) {
        self.outcome = "refused";
        self.refusal = Some(refusal);
        self.detail = Some(bounded(detail));
    }

    fn fail(&mut self, stage: &'static str, detail: impl std::fmt::Display) {
        self.outcome = "failed";
        self.stage = Some(stage);
        self.detail = Some(bounded(detail));
    }
}

/// The job's retained result as the job reply reports it, under the Backup
/// job's kind.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<RestoreOutcome>()?;
    Some(json!({
        (crate::backup::KIND): {
            "operation": outcome.operation,
            "outcome": outcome.outcome,
            "refusal": outcome.refusal,
            "stage": outcome.stage,
            "failure": outcome.detail,
            "errors": outcome.errors,
            "filename": outcome.filename,
            "token": outcome.token,
            "reference": outcome.reference,
            "held": outcome.held,
            "generation": outcome.generation,
            "identity": outcome.identity,
            "binding": outcome.binding,
            "notifications": outcome.notifications.map(|(disabled, cancelled)| json!({ "disabled": disabled, "cancelled": cancelled })),
            "warnings": outcome.warnings,
        }
    }))
}

/// A preparation's progress between steps.
enum Preparing {
    Copying { directory: PathBuf, filename: String, source: File, destination: File, length: u64, copied: u64 },
    /// Copied and synchronized; waits for its staged validation eligibility.
    Copied { directory: PathBuf, filename: String },
    Validated { directory: PathBuf, filename: String, identity: Option<String> },
    /// Migrated; waits for its staged validation eligibility again together
    /// with the transformation's coverage of the `stored` settings bytes.
    Migrated { directory: PathBuf, filename: String, identity: Option<String>, previous: String, stored: u64 },
    Transformed { directory: PathBuf, filename: String, identity: Option<String>, generation: String, binding: Binding },
}

/// An installation's progress between steps.
/// How long a Restore waits for the session's background work, asked to
/// stop, to reach its next safe boundary. Work still running then, such as a
/// physical call on storage that does not return, is met as any other
/// accepted work is.
const BACKGROUND_YIELD: Duration = Duration::from_secs(2);

/// The wait of a preparation or an installation for the session's background
/// work to stop, before anything of the Restore begins: in short slices, so a
/// worker is given up between them.
struct Yielding {
    engine: Weak<Engine>,
    until: Instant,
    then: Option<(Box<dyn Continuation>, Wait)>,
}

impl Continuation for Yielding {
    fn kind(&self) -> &'static str {
        crate::backup::KIND
    }

    fn identity(&self) -> Identity {
        Identity { phase: "restore_yield", ..Identity::default() }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        let now = Instant::now();
        let slice = self.until.min(now + CLOSING_SLICE);
        let ended = execution.stop_requested()
            || now >= self.until
            || self.engine.upgrade().is_none_or(|engine| engine.background_yielded_by(slice));
        if !ended {
            return Next::Await(self, Wait::Yield);
        }
        match self.then.take() {
            Some((next, wait)) => Next::Await(next, wait),
            None => Next::Done(Err("a Restore waited with nothing to go on with".to_owned())),
        }
    }
}

enum Installing {
    /// The read service and write owner were asked to close; confirmed by
    /// the drain of `bound` (or of the session's retirement, if earlier) at
    /// the latest.
    Closing { prepared: Prepared, bound: Retirement, previous: String },
}

enum State {
    Waiting,
    /// A preparation refused before it reserved anything: it ends on its
    /// next turn with that refusal.
    Refused,
    Preparing(Box<Preparing>),
    Installing(Box<Installing>),
    Ended,
}

/// A Restore operation of a Backup job: handed over by
/// `crate::backup::Backing` once its specification names one.
pub struct Restoring {
    composition: Arc<Composition>,
    authority: Arc<Authority>,
    request: Option<Request>,
    /// The zone name a preparation's notification transformation uses.
    zone: Option<String>,
    state: State,
    outcome: RestoreOutcome,
    held: Option<Reservation>,
    /// A preparation's record reservation, split from the job's, until the
    /// authority holds it with the record.
    retained: Option<Reservation>,
    /// The staged validation eligibility, held across the heavy steps.
    unit: Option<Reservation>,
    /// The transformation's coverage of the stored values it reads
    /// (`transform::notifications::demand`), held through that step only.
    transient: Option<Reservation>,
    /// A preparation's claim on the authority ([`Held::Preparing`]) until it
    /// holds its prepared stage; 0 for none. Released when the job ends or is
    /// dropped, whatever ended it.
    claim: u64,
}

impl Restoring {
    /// What the job holds at its largest: its continuation and progress,
    /// its outcome and texts (a recovery reference among them), the paths it
    /// builds, the prepared record and one directory stream; a preparation
    /// or an installation, which compare the native records, also a
    /// comparison's working set ([`Restoring::comparison_bytes`]).
    pub fn structure_bytes(database: &Path) -> u64 {
        let path = allocated(database.as_os_str().len() + DIRECTORY_PREFIX.len() + 16 + 1 + CANDIDATE.len() + 8 + 1);
        allocated(size_of::<Restoring>())
            + allocated(size_of::<Preparing>().max(size_of::<Installing>()))
            + allocated(size_of::<RestoreOutcome>() + 2 * size_of::<usize>())
            + 2 * allocated(MAX_DETAIL_BYTES)
            + allocated(4 * size_of::<&str>())
            + allocated(8 * size_of::<&str>())
            + 2 * allocated(255)
            + 8 * allocated(64)
            + allocated(MAX_ZONE_BYTES)
            + 8 * path
            + (64 << 10)
    }

    /// What a request compares of the native records at most
    /// ([`workspace::COMPARISON_BYTES`]): only a preparation and an
    /// installation compare them.
    pub fn comparison_bytes(request: &Request) -> u64 {
        if matches!(request, Request::Prepare { .. } | Request::Install { .. }) { workspace::COMPARISON_BYTES } else { 0 }
    }

    /// What the authority's record of one Restore holds beside the
    /// authority itself, from its preparation until its discard, settlement
    /// or the process's end: its token, directory, filename, generation and
    /// identity texts. The record's own fixed part is inline in the
    /// authority, allocated once with the composition.
    pub fn retained_bytes(database: &Path) -> u64 {
        let directory = allocated(database.as_os_str().len() + DIRECTORY_PREFIX.len() + 16 + 1);
        allocated(TOKEN_LEN) + directory + allocated(255) + allocated(TOKEN_LEN) + allocated(64)
    }

    /// Takes over a Backup job whose decoded specification is the Restore
    /// operation `request`, and reserves its structure (and, for a
    /// preparation, its record's retained coverage).
    ///
    /// A preparation first claims the authority, before it reserves or waits
    /// for anything: only one preparation is ever in progress, so no two hold
    /// their `Structures` while waiting for what the other holds, and no
    /// competing preparation keeps a reservation or a reservation wait ahead
    /// of the owner. A competing preparation is refused on its next turn,
    /// having reserved nothing and created no stage.
    pub(crate) fn begin(composition: Arc<Composition>, request: Request) -> Next {
        let Some(authority) = composition.restoration().cloned() else {
            return Next::Done(Err("this composition grants no Restore authority".to_owned()));
        };
        let mut restoring = Restoring {
            outcome: RestoreOutcome::new(request.name()),
            composition,
            authority,
            request: None,
            zone: None,
            state: State::Waiting,
            held: None,
            retained: None,
            unit: None,
            transient: None,
            claim: 0,
        };
        if let Request::Prepare { filename, .. } = &request {
            match restoring.authority.claim_preparation() {
                Ok(claim) => restoring.claim = claim,
                Err((refusal, detail)) => {
                    restoring.outcome.filename = Some(filename.clone());
                    restoring.outcome.refuse(refusal, detail);
                    restoring.state = State::Refused;
                    return Next::Await(Box::new(restoring), Wait::Yield);
                }
            }
        }
        let retained = if matches!(request, Request::Prepare { .. }) { Restoring::retained_bytes(&restoring.authority.database) } else { 0 };
        let structure = Restoring::structure_bytes(&restoring.authority.database) + Restoring::comparison_bytes(&request) + retained;
        // What a preparation compares, and what an installation replaces, must
        // not change under it, and neither may be refused for the session's
        // own background work: that work stops first. None is entered while
        // the authority holds anything ([`Authority::while_idle`]).
        let alone = !matches!(request, Request::Prepare { .. } | Request::Install { .. });
        restoring.request = Some(request);
        let wait = Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::Structures, Need::new(0, structure))] };
        match restoring.authority.engine() {
            Some(engine) if !alone && !engine.background_yielded_by(Instant::now()) => {
                let yielding = Yielding { engine: Arc::downgrade(&engine), until: Instant::now() + BACKGROUND_YIELD, then: Some((Box::new(restoring), wait)) };
                Next::Await(Box::new(yielding), Wait::Yield)
            }
            _ => Next::Await(Box::new(restoring), wait),
        }
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.state = State::Ended;
        drop(self.transient.take());
        drop(self.unit.take());
        drop(self.retained.take());
        let outcome = std::mem::replace(&mut self.outcome, RestoreOutcome::new("ended"));
        let settled = execution.settle_processing(
            &format!("database {}", outcome.operation),
            outcome.definite(),
            outcome.detail.as_deref().filter(|_| !outcome.definite()),
            || Some(format!("the database {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain(Arc::new(outcome));
        Next::Done(settled)
    }

    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        let Some(request) = self.request.take() else {
            return Next::Done(Err("the Restore request was not validated".to_owned()));
        };
        if let Request::Prepare { .. } = &request {
            match reservation.split(Resource::Structures, Need::new(0, Restoring::retained_bytes(&self.authority.database))) {
                Ok(retained) => self.retained = Some(retained),
                Err(_) => return Next::Done(Err("the Restore's record coverage was not reserved".to_owned())),
            }
        }
        self.held = Some(reservation);
        if execution.stop_requested() {
            self.outcome.outcome = "stopped";
            return self.end(execution);
        }
        match request {
            Request::Prepare { filename, time_zone } => {
                self.zone = time_zone;
                self.begin_preparation(execution, filename)
            }
            Request::Install { token } => self.begin_installation(execution, &token),
            Request::Settle { token, generation } => {
                self.settle(&token, generation.as_deref());
                self.end(execution)
            }
            Request::Discard { target } => {
                self.discard_request(&target);
                self.end(execution)
            }
            Request::Observe => {
                self.observe();
                self.end(execution)
            }
        }
    }

    // ---- Preparation ----

    fn discard(&mut self, directory: &Path) {
        if fs::remove_dir_all(directory).is_err() {
            self.outcome.warnings.push("stage_cleanup");
        }
    }

    /// Opens the selected Backup as the source the Restore owns from now on,
    /// and the private stage.
    fn begin_preparation(mut self: Box<Self>, execution: &Execution<'_>, filename: String) -> Next {
        self.outcome.filename = Some(filename.clone());
        if self.authority.migrations.is_none() {
            self.outcome.refuse("unsupported", "this composition has no native initializer to prepare a Restore with");
            return self.end(execution);
        }
        // Claimed when the job began (`Restoring::begin`), before anything
        // was reserved.
        if !self.authority.owns_preparation(self.claim) {
            self.outcome.refuse("busy", "another Restore holds the authority");
            return self.end(execution);
        }
        match examine_material(&self.authority.database) {
            Ok((unsettled, _)) if unsettled.is_empty() => {}
            Ok(_) => {
                self.outcome.refuse("unsettled", "the material of an earlier Restore is not settled");
                return self.end(execution);
            }
            Err(e) => {
                self.outcome.fail("source", format_args!("the database directory cannot be examined: {e}"));
                return self.end(execution);
            }
        }
        let Some(managed) = self.composition.backups().cloned() else {
            self.outcome.refuse("unsupported", "this composition grants no managed Backup authority");
            return self.end(execution);
        };
        if !crate::backup::is_managed(&filename) {
            self.outcome.refuse("not_managed", "the selected name is not a managed Backup");
            return self.end(execution);
        }
        let source = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(managed.directory().join(&filename))
        {
            Ok(source) => source,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.outcome.refuse("not_found", "the selected Backup does not exist");
                return self.end(execution);
            }
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                self.outcome.outcome = "invalid";
                self.outcome.errors.push(crate::backup::message::SYMLINK);
                return self.end(execution);
            }
            Err(e) => {
                self.outcome.fail("source", format_args!("the selected Backup cannot be opened: {e}"));
                return self.end(execution);
            }
        };
        let metadata = match source.metadata() {
            Ok(metadata) => metadata,
            Err(e) => {
                self.outcome.fail("source", format_args!("the selected Backup cannot be examined: {e}"));
                return self.end(execution);
            }
        };
        if !metadata.is_file() || metadata.len() == 0 {
            self.outcome.outcome = "invalid";
            self.outcome.errors.push(if metadata.is_file() { crate::backup::message::EMPTY } else { crate::backup::message::NOT_FILE });
            return self.end(execution);
        }
        if managed.is_live(&metadata) {
            self.outcome.refuse("active_database", "the selected file is the live application database");
            return self.end(execution);
        }
        let directory = match self.authority.create_directory() {
            Ok(directory) => directory,
            Err(e) => {
                self.outcome.fail("stage", format_args!("the private Restore directory cannot be created: {e}"));
                return self.end(execution);
            }
        };
        let destination = match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(directory.join(STAGE)) {
            Ok(destination) => destination,
            Err(e) => {
                self.discard(&directory);
                self.outcome.fail("stage", format_args!("the private stage cannot be created: {e}"));
                return self.end(execution);
            }
        };
        let length = metadata.len();
        self.state = State::Preparing(Box::new(Preparing::Copying { directory, filename, source, destination, length, copied: 0 }));
        Next::Await(self, Wait::Yield)
    }

    fn prepare_step(mut self: Box<Self>, execution: &Execution<'_>, preparing: Preparing) -> Next {
        match preparing {
            Preparing::Copying { directory, filename, mut source, mut destination, length, copied } => {
                let step = (&mut source).take(COPY_BYTES_PER_STEP);
                match io::copy(&mut { step }, &mut destination) {
                    Ok(0) => {
                        if copied != length {
                            self.discard(&directory);
                            self.outcome.fail("source", "the selected Backup changed length while it was copied");
                            return self.end(execution);
                        }
                        let synced = destination.sync_all().and_then(|()| sync_directory(&directory));
                        drop((source, destination));
                        if let Err(e) = synced {
                            self.discard(&directory);
                            self.outcome.fail("stage", format_args!("the private stage cannot be synchronized: {e}"));
                            return self.end(execution);
                        }
                        self.state = State::Preparing(Box::new(Preparing::Copied { directory, filename }));
                        Next::Await(self, eligibility())
                    }
                    Ok(moved) => {
                        let copied = copied + moved;
                        execution.progress(copied.min(length), length);
                        self.state = State::Preparing(Box::new(Preparing::Copying { directory, filename, source, destination, length, copied }));
                        Next::Await(self, Wait::Yield)
                    }
                    Err(e) => {
                        drop((source, destination));
                        self.discard(&directory);
                        self.outcome.fail("source", format_args!("the selected Backup cannot be copied: {e}"));
                        self.end(execution)
                    }
                }
            }
            Preparing::Copied { directory, filename } => self.validate(execution, directory, filename),
            Preparing::Validated { directory, filename, identity } => self.migrate(execution, directory, filename, identity),
            Preparing::Migrated { directory, filename, identity, previous, stored } => {
                self.transform(execution, directory, filename, identity, &previous, stored)
            }
            Preparing::Transformed { directory, filename, identity, generation, binding } => {
                self.finish(execution, directory, filename, identity, generation, binding)
            }
        }
    }

    /// Step 1: the copy is validated as a listed Backup is, and its logical
    /// identity examined without change (MS-WP4-D01-R3).
    fn validate(mut self: Box<Self>, execution: &Execution<'_>, directory: PathBuf, filename: String) -> Next {
        let stage = directory.join(STAGE);
        let validated = crate::backup::check(&stage, &execution.stop_signal());
        let validity = match validated {
            crate::backup::Validated { validation: crate::backup::Validation::Interrupted, .. } => {
                self.discard(&directory);
                self.outcome.outcome = "stopped";
                return self.end(execution);
            }
            crate::backup::Validated { closed: false, .. } => {
                self.discard(&directory);
                self.outcome.fail("validation", "the stage's validation connection did not close");
                return self.end(execution);
            }
            crate::backup::Validated { validation: crate::backup::Validation::Checked(validity), .. } => validity,
        };
        if !validity.valid() {
            self.discard(&directory);
            self.outcome.outcome = "invalid";
            self.outcome.errors = validity.errors;
            return self.end(execution);
        }
        let examined = (|| -> rusqlite::Result<Result<Option<String>, ()>> {
            let conn = Connection::open_with_flags(&stage, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
            let table: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'app_meta')", [], |row| row.get(0))?;
            let standing = if table { crate::persistence::identity::read(&conn)? } else { Ok(crate::persistence::identity::Standing::Absent) };
            conn.close().map_err(|(_, e)| e)?;
            Ok(match standing {
                Ok(crate::persistence::identity::Standing::Established(identity)) => Ok(Some(identity.hex().as_str().to_owned())),
                Ok(crate::persistence::identity::Standing::Absent) => Ok(None),
                Err(crate::persistence::identity::Invalid) => Err(()),
            })
        })();
        match examined {
            Ok(Ok(identity)) => {
                self.state = State::Preparing(Box::new(Preparing::Validated { directory, filename, identity }));
                Next::Await(self, Wait::Yield)
            }
            Ok(Err(())) => {
                self.discard(&directory);
                self.outcome.refuse("malformed_identity", "the Backup holds a malformed logical database identity, which is never repaired or replaced");
                self.end(execution)
            }
            Err(e) => {
                self.discard(&directory);
                self.outcome.fail("validation", format_args!("the Backup's logical identity cannot be examined: {e}"));
                self.end(execution)
            }
        }
    }

    /// Step 4: the native initializer migrates the stage (never creating
    /// it, never writing its identity or rotating its generation).
    fn migrate(mut self: Box<Self>, execution: &Execution<'_>, directory: PathBuf, filename: String, identity: Option<String>) -> Next {
        use crate::persistence::initialize::{self, Creation, Installation as Candidate};
        let migrations = self.authority.migrations.clone().unwrap_or_default();
        match initialize::initialize(&directory.join(STAGE), &migrations, Creation::Refused, Candidate::Authorized) {
            Ok(initialized) => {
                // The stored settings document is measured without being
                // read, so its coverage is reserved before it is read.
                let stored = match measure_settings(&directory.join(STAGE)) {
                    Ok(stored) => stored,
                    Err(e) => {
                        self.discard(&directory);
                        self.outcome.fail("transformation", format_args!("the stored release notification settings cannot be measured: {e}"));
                        return self.end(execution);
                    }
                };
                // The eligibility unit is given back and taken again with
                // that coverage, so neither is held while waiting for the
                // other.
                drop(self.unit.take());
                self.state = State::Preparing(Box::new(Preparing::Migrated { directory, filename, identity, previous: initialized.generation, stored }));
                self.await_beside_holding(execution, Class::Ordinary, transformation(stored))
            }
            Err(e) => {
                self.discard(&directory);
                self.outcome.fail("migration", initialize::report::failure_line(&e));
                self.end(execution)
            }
        }
    }

    /// Steps 5 to 7: the Restore transactions, the workspace binding and the
    /// preliminary record comparison, in one transaction of the stage, with
    /// the live database attached read-only and read in that transaction.
    /// The stored settings document is read only within the `stored` bytes
    /// the held coverage was reserved for.
    fn transform(
        mut self: Box<Self>,
        execution: &Execution<'_>,
        directory: PathBuf,
        filename: String,
        identity: Option<String>,
        previous: &str,
        stored: u64,
    ) -> Next {
        let root_label = crate::recovery::job::PRODUCTION_ROOT_LABEL;
        let zone = self.zone.clone().unwrap_or_else(transform::notifications::zone_name);
        type Transformed = (Binding, transform::notifications::Disabled, String);
        let transformed = (|| -> Result<Result<Transformed, Incompatible>, (&'static str, String)> {
            let conn = open_attached(&directory.join(STAGE), &self.authority.database, true)
                .map_err(|e| ("workspace", format!("the stage and the live database cannot be opened together: {e}")))?;
            let failed = |e: rusqlite::Error| ("transformation", e.to_string());
            conn.execute_batch("BEGIN DEFERRED").map_err(failed)?;
            let body = (|| -> Result<Result<Transformed, Incompatible>, (&'static str, String)> {
                let unreadable = |e: rusqlite::Error| ("workspace", format!("the live database's workspace and records cannot be read: {e}"));
                // The live generation is read only so that the fresh one
                // differs from it: an absent one excludes nothing, but one
                // that is present and not a generation is never relied on.
                let live_generation = match live_meta(&conn, GENERATION_KEY, GENERATION_BYTES, is_generation).map_err(unreadable)? {
                    Ok(generation) => generation.unwrap_or_default(),
                    Err(unusable) => {
                        return Err((
                            "workspace",
                            format!("the live database's workspace and records cannot be read: its creation generation {}", unusable.describe()),
                        ));
                    }
                };
                let live_token = match live_token(&conn).map_err(unreadable)? {
                    Ok(token) => token,
                    Err(incompatible) => return Ok(Err(incompatible)),
                };
                let generation = loop {
                    match random_hex(16) {
                        Ok(candidate) if candidate != previous && candidate != live_generation => break candidate,
                        Ok(_) => {}
                        Err(e) => return Err(("generation", format!("a fresh creation generation cannot be drawn: {e}"))),
                    }
                };
                let now = now_iso();
                let failed = |what: &str, e: rusqlite::Error| ("transformation", format!("{what}: {e}"));
                transform::reset_generated_images(&conn, &now).map_err(|e| failed("the generated-image publications cannot be reset", e))?;
                let disabled = transform::notifications::disable(&conn, &now, &zone, stored)
                    .map_err(|e| failed("release notifications cannot be disabled", e))?;
                transform::invalidate_note_deletion_snapshots(&conn).map_err(|e| failed("note deletion snapshots cannot be invalidated", e))?;
                let Some(token) = live_token.as_deref() else {
                    return Ok(Err(Incompatible::Ownership("the live database holds no workspace token")));
                };
                let binding = match workspace::bind(&conn, token, root_label) {
                    Ok(binding) => binding,
                    Err(incompatible) => return Ok(Err(incompatible)),
                };
                match workspace::compare(&conn, None) {
                    Ok(Ok(())) => {}
                    Ok(Err(incompatible)) => return Ok(Err(incompatible)),
                    Err(e) => return Err(("workspace", format!("the native records cannot be compared: {e}"))),
                }
                let records = Write::staged(&conn, previous);
                let legacy = |e: PersistenceError| ("transformation", format!("the legacy recovery records cannot be carried over: {e}"));
                if self.composition.legacy_adoption() == LegacyAdoption::Active
                    && adoption::adopt_staged(&records, root_label, &|| execution.stop_requested()).map_err(legacy)?.is_none()
                {
                    return Err(("transformation", INTERRUPTED.to_owned()));
                }
                records.retain_sources(&now).map_err(legacy)?;
                transform::rotate_generation(&conn, previous, &generation).map_err(|e| ("transformation", e))?;
                if !carries_identity(&conn, identity.as_deref()).map_err(|e| ("transformation", e.to_string()))? {
                    return Err(("transformation", "the stage's logical identity changed during preparation".to_owned()));
                }
                Ok(Ok((binding, disabled, generation)))
            })();
            let result = match body {
                Ok(Ok(done)) => conn.execute_batch("COMMIT").map_err(failed).map(|()| Ok(done)),
                other => {
                    let _ = conn.execute_batch("ROLLBACK");
                    other
                }
            };
            let closed = conn.close().map_err(|(_, e)| ("transformation", format!("the stage did not close: {e}")));
            let result = result?;
            closed?;
            Ok(result)
        })();
        drop(self.transient.take());
        match transformed {
            Ok(Ok((binding, disabled, generation))) => {
                self.outcome.binding = Some(binding.name());
                self.outcome.notifications = Some((disabled.disabled, disabled.cancelled));
                self.state = State::Preparing(Box::new(Preparing::Transformed { directory, filename, identity, generation, binding }));
                Next::Await(self, Wait::Yield)
            }
            Ok(Err(incompatible)) => {
                self.discard(&directory);
                self.outcome.refuse(incompatible.code(), incompatible.detail());
                self.end(execution)
            }
            Err((stage, e)) => {
                self.discard(&directory);
                if e == INTERRUPTED {
                    self.outcome.outcome = "stopped";
                } else {
                    self.outcome.fail(stage, e);
                }
                self.end(execution)
            }
        }
    }

    /// Step 8: a verified standalone stage, held by the authority.
    fn finish(
        mut self: Box<Self>,
        execution: &Execution<'_>,
        directory: PathBuf,
        filename: String,
        identity: Option<String>,
        generation: String,
        binding: Binding,
    ) -> Next {
        let stage = directory.join(STAGE);
        let verified = verify_stage(&stage, &generation, identity.as_deref(), &execution.stop_signal());
        drop(self.unit.take());
        if let Err(e) = verified {
            self.discard(&directory);
            if e == INTERRUPTED {
                self.outcome.outcome = "stopped";
            } else {
                self.outcome.fail("verification", e);
            }
            return self.end(execution);
        }
        let token = match random_hex(16) {
            Ok(token) => token,
            Err(e) => {
                self.discard(&directory);
                self.outcome.fail("stage", format_args!("the preparation cannot be named: {e}"));
                return self.end(execution);
            }
        };
        let Some(retained) = self.retained.take() else {
            self.discard(&directory);
            self.outcome.fail("stage", "the preparation's record coverage is not held");
            return self.end(execution);
        };
        // The claim of the preparation in progress becomes the prepared stage
        // in one transition under the authority's lock.
        let mut slot = self.authority.slot();
        if !matches!(slot.held, Held::Preparing { claim } if self.claim != 0 && claim == self.claim) {
            drop(slot);
            self.discard(&directory);
            self.outcome.refuse("busy", "another Restore holds the authority");
            return self.end(execution);
        }
        slot.held = Held::Prepared(Prepared { token: token.clone(), directory, filename, generation, identity: identity.clone(), binding, retained });
        self.claim = 0;
        drop(slot);
        self.outcome.outcome = "prepared";
        self.outcome.token = Some(token);
        self.outcome.identity = Some(if identity.is_some() { "carried" } else { "absent" });
        self.outcome.generation = Some(self.composition.generation());
        self.end(execution)
    }

    // ---- Installation ----

    /// Discards the preparation an installation owns, before anything of
    /// the live database was touched: its token concludes as discarded.
    fn conclude_discard(&mut self, prepared: Prepared) {
        let Prepared { token, directory, retained, .. } = prepared;
        self.discard(&directory);
        drop(retained);
        let mut slot = self.authority.slot();
        if matches!(slot.held, Held::Installing { .. }) {
            slot.held = Held::Empty;
        }
        slot.concluded = Concluded::new(&token, "discarded");
    }

    /// A refusal before any service closed: the exclusion (if established)
    /// ends and the preparation is discarded.
    fn refuse_installation(&mut self, prepared: Prepared, engine: Option<&Engine>, refusal: &'static str, detail: String) {
        if let Some(engine) = engine {
            engine.end_exclusion();
            if let Some(reads) = self.authority.reads.get() {
                reads.admit();
            }
        }
        self.conclude_discard(prepared);
        self.outcome.refuse(refusal, detail);
    }

    /// Steps 9 to 11, then the closure of the session's connections.
    fn begin_installation(mut self: Box<Self>, execution: &Execution<'_>, token: &str) -> Next {
        self.outcome.generation = Some(self.composition.generation());
        let prepared = {
            let mut slot = self.authority.slot();
            match std::mem::replace(&mut slot.held, Held::Empty) {
                Held::Prepared(prepared) if prepared.token == token => {
                    slot.held = Held::Installing { reference: reference_of(prepared.token.as_bytes()) };
                    prepared
                }
                other => {
                    slot.held = other;
                    drop(slot);
                    self.outcome.refuse("not_prepared", "no preparation of this Restore is held");
                    return self.end(execution);
                }
            }
        };
        self.outcome.filename = Some(prepared.filename.clone());
        self.outcome.token = Some(prepared.token.clone());
        let (Some(engine), Some(reads)) = (self.authority.engine(), self.authority.reads.get().cloned()) else {
            self.refuse_installation(prepared, None, "unsupported", "the composition's database services cannot be replaced".to_owned());
            return self.end(execution);
        };
        if execution.stop_requested() || engine.retirement().is_some() {
            self.refuse_installation(prepared, None, "retiring", "the session is retiring; nothing was replaced".to_owned());
            return self.end(execution);
        }
        // Decided with the exclusion in one acquisition of the job table's
        // lock: a competing submission is either already counted here or
        // refused from now on.
        if !engine.exclude_alone(execution.id()) {
            let (refusal, detail) = if engine.retirement().is_some() {
                ("retiring", "the session is retiring; nothing was replaced")
            } else {
                ("conflict", "other work of the session is accepted; the Restore waits for none of it")
            };
            self.refuse_installation(prepared, None, refusal, detail.to_owned());
            return self.end(execution);
        }
        // Reads are refused from the same point; one accepted just before
        // is served before the suspension below confirms the closure.
        reads.exclude();
        if let Some(group) = self.authority.frontend.get().copied() {
            match database_objects(&self.authority.database).and_then(|objects| group_refers(group, &objects)) {
                Ok(false) => {}
                Ok(true) => {
                    self.refuse_installation(prepared, Some(&*engine), "frontend_open", "the web application still holds the application database open".to_owned());
                    return self.end(execution);
                }
                Err(e) => {
                    self.refuse_installation(
                        prepared,
                        Some(&*engine),
                        "frontend_unconfirmed",
                        format!("the web application's descriptors cannot be inspected: {e}"),
                    );
                    return self.end(execution);
                }
            }
        }
        // Step 11: compatibility once physical issue has stopped.
        if let Err((refusal, detail)) = self.final_compatibility(&prepared) {
            self.refuse_installation(prepared, Some(&*engine), refusal, detail);
            return self.end(execution);
        }
        let previous = self.composition.generation();
        let start = Instant::now();
        let bound = Retirement::new(start, start + crate::jobs::RETIREMENT_BUDGET);
        reads.suspend();
        engine.close_writer();
        self.state = State::Installing(Box::new(Installing::Closing { prepared, bound, previous }));
        Next::Await(self, Wait::Yield)
    }

    fn final_compatibility(&self, prepared: &Prepared) -> Result<(), (&'static str, String)> {
        let marker = self.composition.workspace_marker().map_err(|e| ("workspace_inaccessible", e.to_string()))?;
        let conn = open_attached(&prepared.directory.join(STAGE), &self.authority.database, false)
            .map_err(|e| ("verification", format!("the stage and the live database cannot be opened together: {e}")))?;
        let compared = (|| -> Result<(), (&'static str, String)> {
            conn.execute_batch("BEGIN DEFERRED").map_err(|e| ("verification", e.to_string()))?;
            let token = match live_token(&conn).map_err(|e| ("workspace", format!("the live database cannot be read: {e}")))? {
                Ok(token) => token,
                Err(incompatible) => return Err((incompatible.code(), incompatible.detail())),
            };
            if marker.is_none() || marker != token {
                let incompatible = Incompatible::Ownership("the workspace's marker does not hold the live database's token");
                return Err((incompatible.code(), incompatible.detail()));
            }
            match workspace::compare(&conn, Some(self.composition.workspace())) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(incompatible)) => Err((incompatible.code(), incompatible.detail())),
                Err(e) => Err(("verification", e.to_string())),
            }
        })();
        let _ = conn.execute_batch("COMMIT");
        let closed = conn.close().map_err(|(_, e)| ("verification", format!("the comparison connection did not close: {e}")));
        compared?;
        closed
    }

    /// The closure of the session's database services, awaited in bounded
    /// slices; then the confirmation of closure and the replacement.
    fn install_step(mut self: Box<Self>, execution: &Execution<'_>, installing: Installing) -> Next {
        let Installing::Closing { prepared, bound, previous } = installing;
        let (Some(engine), Some(reads)) = (self.authority.engine(), self.authority.reads.get().cloned()) else {
            self.conclude_discard(prepared);
            return self.unavailable(execution, "the composition's database services are gone");
        };
        // RET-01: the closure's own bound, never renewed, or the session's
        // retirement if that ends earlier.
        let bound = engine.retirement().map_or(bound, |retirement| bound.earliest(retirement));
        let slice = bound.drain.min(Instant::now() + CLOSING_SLICE);
        let writer = engine.writer_close_settled_by(slice);
        let readers = writer.and_then(|_| reads.suspension_settled_by(slice));
        let (Some(writer), Some(readers)) = (writer, readers) else {
            if Instant::now() >= bound.drain {
                // Original untouched, its services not confirmed closed:
                // replacement is refused and the composition stays excluded.
                self.conclude_discard(prepared);
                return self.unavailable(execution, "the database services did not close by the retirement bound; nothing was replaced");
            }
            self.state = State::Installing(Box::new(Installing::Closing { prepared, bound, previous }));
            return Next::Await(self, Wait::Yield);
        };
        if !(writer && readers) {
            self.conclude_discard(prepared);
            return self.unavailable(execution, "the session's database connections did not close cleanly; nothing was replaced");
        }
        if engine.retirement().is_some() {
            return self.retiring(execution, prepared);
        }
        // The services closed; any other descriptor of this process still
        // referring to the database, or one that cannot be examined, leaves
        // the replacement unconfirmed. Nothing was moved, so the original is
        // reopened for its generation.
        let own = database_objects(&self.authority.database).and_then(|objects| table_refers(Path::new("/proc/self/fd"), &objects));
        if !matches!(own, Ok(false)) {
            let why = match own {
                Err(e) => format!("the native process's descriptors cannot be examined: {e}"),
                _ => "a database descriptor of the native process remains open".to_owned(),
            };
            return self.reopen_original(execution, prepared, &previous, "closure_unconfirmed", &why);
        }
        if let Some(group) = self.authority.frontend.get().copied() {
            let frontend = database_objects(&self.authority.database).and_then(|objects| group_refers(group, &objects));
            if !matches!(frontend, Ok(false)) {
                let why = match frontend {
                    Err(e) => format!("the web application's descriptors cannot be examined: {e}"),
                    _ => "the web application holds the application database open".to_owned(),
                };
                return self.reopen_original(execution, prepared, &previous, "frontend_open", &why);
            }
        }
        // The last observation of host retirement before the first
        // irreversible move.
        if engine.retirement().is_some() {
            return self.retiring(execution, prepared);
        }
        self.replace(execution, prepared, &previous)
    }

    /// Host retirement began while the services closed and before anything
    /// moved: nothing is replaced, the preparation is discarded and the
    /// services stay closed for the session's end.
    fn retiring(mut self: Box<Self>, execution: &Execution<'_>, prepared: Prepared) -> Next {
        self.conclude_discard(prepared);
        self.outcome.refuse("retiring", "the session began retiring before anything was replaced; the original database is unchanged");
        self.end(execution)
    }

    /// Forgets what the session observed of the managed Backups: which file is
    /// the live database changes with a replacement. A Restore only ever
    /// clears those observations and never reads them; what it installs it
    /// has validated itself, completely, from its own copy.
    fn forget_observations(&self) {
        if let Some(managed) = self.composition.backups() {
            managed.forget_observations();
        }
    }

    /// Steps 14 to 18.
    fn replace(mut self: Box<Self>, execution: &Execution<'_>, prepared: Prepared, previous: &str) -> Next {
        self.forget_observations();
        let database = self.authority.database.clone();
        let directory = prepared.directory.clone();
        let original = directory.join(ORIGINAL);
        // The original and its sidecars, moved as one recoverable set; each
        // completed move is tracked.
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let set = std::iter::once((database.clone(), original.clone()))
            .chain(SIDECARS.iter().map(|suffix| (with_suffix(&database, suffix), with_suffix(&original, suffix))));
        for (from, to) in set {
            match fs::rename(&from, &to) {
                Ok(()) => moved.push((from, to)),
                Err(e) if e.kind() == io::ErrorKind::NotFound && !moved.is_empty() => {}
                Err(e) => {
                    return self.move_back(execution, prepared, previous, moved, None, format!("the original database cannot be retained: {e}"));
                }
            }
        }
        if let Err(e) = sync_directory(&directory).and_then(|()| sync_directory(self.authority.parent())) {
            return self.move_back(execution, prepared, previous, moved, None, format!("the retained original is not confirmed durable: {e}"));
        }
        if let Err(e) = fs::rename(directory.join(STAGE), &database).and_then(|()| sync_directory(self.authority.parent())) {
            let installed = fs::symlink_metadata(&database).is_ok();
            return self.move_back(execution, prepared, previous, moved, installed.then_some(()), format!("the prepared database cannot be installed: {e}"));
        }
        // Step 17: reopened without creation and verified.
        let verified = verify_installed(&database, &prepared);
        let store = verified.and_then(|()| Store::open_expecting(&database, &prepared.generation).map_err(|e| format!("the installed database cannot be opened: {e}")));
        let store = match store {
            Ok(store) => store,
            Err(e) => return self.move_back(execution, prepared, previous, moved, Some(()), format!("the installed database failed verification: {e}")),
        };
        // Step 18: the new supervised database session.
        let (Some(engine), Some(reads)) = (self.authority.engine(), self.authority.reads.get().cloned()) else {
            let _ = store.close();
            return self.unavailable(execution, "the composition's database services are gone");
        };
        #[cfg(test)]
        tests::fault::before_reopen(&database);
        if let Err((e, store)) = engine.reopen_writer(store) {
            let closed = store.is_none_or(|store| store.close().is_ok());
            if !closed {
                return self.unavailable(execution, format!("the installed database's write owner failed and its store did not close: {e}"));
            }
            if engine.retirement().is_some() {
                // Verified and in place, but the session retired before its
                // services could restart: it is left installed, unadopted,
                // with the original retained beside it for the operator.
                return self.unavailable(execution, "the replacement is installed and verified, but the session retired before it was adopted");
            }
            return self.move_back(execution, prepared, previous, moved, Some(()), format!("the installed database's write owner cannot start: {e}"));
        }
        if let Err(e) = reads.resume(&prepared.generation) {
            return self.unavailable(execution, format!("the read service cannot be started on the installed database: {e}"));
        }
        self.composition.set_generation(&prepared.generation);
        engine.exclude_but(crate::backup::KIND);
        self.outcome.outcome = "installed";
        self.outcome.generation = Some(prepared.generation.clone());
        self.outcome.identity = Some(if prepared.identity.is_some() { "carried" } else { "absent" });
        self.outcome.binding = Some(prepared.binding.name());
        let Prepared { token, generation, retained, .. } = prepared;
        self.authority.slot().held = Held::Adopting(Adopting { token, directory, generation, _retained: retained });
        self.end(execution)
    }

    /// Returns the original's set (and with `installed` the candidate aside
    /// first), reopens it and restarts the services for `previous`.
    fn move_back(
        self: Box<Self>,
        execution: &Execution<'_>,
        prepared: Prepared,
        previous: &str,
        moved: Vec<(PathBuf, PathBuf)>,
        installed: Option<()>,
        why: String,
    ) -> Next {
        let database = self.authority.database.clone();
        let candidate = prepared.directory.join(CANDIDATE);
        let aside = installed.map_or(Ok(()), |()| {
            std::iter::once((database.clone(), candidate.clone()))
                .chain(SIDECARS.iter().map(|suffix| (with_suffix(&database, suffix), with_suffix(&candidate, suffix))))
                .try_for_each(|(from, to)| match fs::rename(&from, &to) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                })
        });
        let returned = aside.and_then(|()| moved.iter().rev().try_for_each(|(from, to)| fs::rename(to, from)));
        let synced = returned.and_then(|()| sync_directory(self.authority.parent()));
        if let Err(e) = synced {
            return self.unavailable(execution, format!("{why}; the original could not be returned: {e}"));
        }
        self.reopen_original(execution, prepared, previous, "", &why)
    }

    /// Reopens the original for `previous` and restarts the services:
    /// `recovered` (or, before anything moved, `refused` with `refusal`).
    /// Either way its client adopts it again before the exclusion ends.
    fn reopen_original(mut self: Box<Self>, execution: &Execution<'_>, prepared: Prepared, previous: &str, refusal: &'static str, why: &str) -> Next {
        self.forget_observations();
        let (Some(engine), Some(reads)) = (self.authority.engine(), self.authority.reads.get().cloned()) else {
            return self.unavailable(execution, "the composition's database services are gone");
        };
        let store = match Store::open_expecting(&self.authority.database, previous) {
            Ok(store) => store,
            Err(e) => return self.unavailable(execution, format!("{why}; the original cannot be reopened: {e}")),
        };
        if let Err((e, store)) = engine.reopen_writer(store) {
            let _ = store.map(Store::close);
            return self.unavailable(execution, format!("{why}; the original's write owner cannot start: {e}"));
        }
        if let Err(e) = reads.resume(previous) {
            return self.unavailable(execution, format!("{why}; the original's read service cannot start: {e}"));
        }
        let candidate_aside = fs::symlink_metadata(prepared.directory.join(CANDIDATE)).is_ok();
        engine.exclude_but(crate::backup::KIND);
        self.outcome.generation = Some(previous.to_owned());
        if refusal.is_empty() || candidate_aside {
            self.outcome.outcome = "recovered";
            self.outcome.detail = Some(bounded(why));
        } else {
            self.outcome.refuse(refusal, why);
        }
        let Prepared { token, directory, retained, .. } = prepared;
        self.authority.slot().held = Held::Adopting(Adopting { token, directory, generation: previous.to_owned(), _retained: retained });
        self.end(execution)
    }

    /// The composition could not be confirmed serving a database: it stays
    /// excluded, and the material stays where it is.
    fn unavailable(mut self: Box<Self>, execution: &Execution<'_>, why: impl std::fmt::Display) -> Next {
        self.forget_observations();
        if let Some(engine) = self.authority.engine() {
            // Never narrowed again: only the process's end releases it.
            engine.exclude();
        }
        self.authority.slot().held = Held::Unavailable;
        self.outcome.outcome = "unavailable";
        self.outcome.generation = None;
        self.outcome.detail = Some(bounded(why));
        self.end(execution)
    }

    // ---- Settlement and discard ----

    /// Settles this Restore's adoption by the client that adopted
    /// `generation`, or settles away its unused preparation.
    fn settle(&mut self, token: &str, generation: Option<&str>) {
        self.outcome.token = Some(token.to_owned());
        let mut slot = self.authority.slot();
        let directory = match std::mem::replace(&mut slot.held, Held::Empty) {
            Held::Adopting(adopting) if adopting.token == token => {
                if generation != Some(adopting.generation.as_str()) || self.composition.generation() != adopting.generation {
                    slot.held = Held::Adopting(adopting);
                    drop(slot);
                    self.outcome.refuse("generation_mismatch", "the settlement does not name the generation this Restore serves");
                    self.outcome.generation = Some(self.composition.generation());
                    return;
                }
                slot.concluded = Concluded::new(token, "settled");
                drop(slot);
                self.forget_observations();
                // The adoption is settled: new work is admitted again.
                if let Some(engine) = self.authority.engine() {
                    engine.end_exclusion();
                }
                if let Some(reads) = self.authority.reads.get() {
                    reads.admit();
                }
                adopting.directory
            }
            Held::Prepared(prepared) if prepared.token == token => {
                slot.concluded = Concluded::new(token, "settled");
                drop(slot);
                prepared.directory
            }
            other => {
                slot.held = other;
                let concluded = Concluded::of(&slot, token);
                drop(slot);
                self.outcome.generation = Some(self.composition.generation());
                match concluded {
                    // Nothing of this token is held any more: a repeated
                    // request is answered as the first one ended.
                    Some(_) => self.outcome.outcome = "settled",
                    None => self.outcome.refuse("not_held", "no Restore of this token awaits settlement"),
                }
                return;
            }
        };
        self.outcome.generation = Some(self.composition.generation());
        if fs::remove_dir_all(&directory).and_then(|()| sync_directory(self.authority.parent())).is_ok() {
            self.outcome.outcome = "settled";
        } else {
            self.outcome.outcome = "incomplete";
            self.outcome.warnings.push("material_cleanup");
        }
    }

    /// Discards the one reversible preparation `target` names, if the
    /// authority holds it idle now. Decided under the authority's lock, which
    /// every installation, establishment and discard takes: a preparation an
    /// installation owns, installed, recovered or uncertain material, and any
    /// preparation other than the named one, stay as they are. A target that
    /// names the last concluded preparation is answered as it ended, so a
    /// repeated or delayed discard reports the first one's outcome.
    fn discard_request(&mut self, target: &Target) {
        self.outcome.generation = Some(self.composition.generation());
        match target {
            Target::Token(token) => self.outcome.token = Some(token.clone()),
            Target::Reference(reference) => self.outcome.reference = Some(hex(reference)),
        }
        let mut slot = self.authority.slot();
        let prepared = match std::mem::replace(&mut slot.held, Held::Empty) {
            Held::Prepared(prepared) if target.names(prepared.token.as_bytes()) => prepared,
            other => {
                let reference = target.reference();
                // Whether the named preparation is held beyond reversal.
                let protected = match &other {
                    Held::Installing { reference: installing } => *installing == reference,
                    Held::Adopting(adopting) => reference_of(adopting.token.as_bytes()) == reference,
                    // Uncertain material: nothing is discarded while it is held.
                    Held::Unavailable => true,
                    // A preparation in progress has no token or reference
                    // yet, so no target names it; it is never idle material.
                    Held::Empty | Held::Preparing { .. } | Held::Prepared(_) => false,
                };
                slot.held = other;
                let concluded = Concluded::named(&slot, target);
                drop(slot);
                match (concluded, protected) {
                    (Some(outcome), _) => self.outcome.outcome = if outcome == "discarded" { "discarded" } else { "settled" },
                    (None, true) => self.outcome.refuse(
                        "not_reversible",
                        "the Restore's preparation is being installed, adopted or uncertain; it is never discarded",
                    ),
                    (None, false) => self.outcome.refuse("not_held", "the named reversible preparation is not held"),
                }
                return;
            }
        };
        slot.concluded = Concluded::new(&prepared.token, "discarded");
        drop(slot);
        self.outcome.outcome = "discarded";
        self.discard(&prepared.directory);
    }

    /// Reports what the authority holds and, for a reversible preparation,
    /// its recovery reference, never its token: a client whose token or
    /// reply was lost discards that preparation by the reference.
    fn observe(&mut self) {
        self.outcome.generation = Some(self.composition.generation());
        let slot = self.authority.slot();
        let (held, reference) = match &slot.held {
            Held::Empty => ("none", None),
            // In progress: not reversible material, so no reference.
            Held::Preparing { .. } => ("preparing", None),
            Held::Prepared(prepared) => ("prepared", Some(reference_of(prepared.token.as_bytes()))),
            Held::Installing { .. } => ("installing", None),
            Held::Adopting(_) => ("adopting", None),
            Held::Unavailable => ("unavailable", None),
        };
        drop(slot);
        self.outcome.outcome = "observed";
        self.outcome.held = Some(held);
        self.outcome.reference = reference.map(|reference| hex(&reference));
    }
}

/// The wait for one unit of the staged validation eligibility.
fn eligibility() -> Wait {
    Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::StagedValidations, Need::count(1))] }
}

/// What the transformation waits for: one unit of the staged validation
/// eligibility together with the coverage of a stored settings document of
/// `stored` bytes. A coverage the ledger can never grant beside what the
/// preparation holds ends it as failed for its capacity, with the stage
/// discarded ([`Restoring::await_beside_holding`]).
fn transformation(stored: u64) -> Vec<(Resource, Need)> {
    vec![
        (Resource::StagedValidations, Need::count(1)),
        (Resource::Structures, Need::new(0, transform::notifications::demand(stored))),
    ]
}

/// The truthful failure of a Restore whose capacity can never be reserved.
fn capacity_failure(exhausted: crate::jobs::resources::Exhausted) -> String {
    format!("the Restore's capacity can never be reserved: {exhausted}")
}

/// The stage's stored settings document's length, measured without reading
/// it, through a connection of its own that is closed again.
fn measure_settings(stage: &Path) -> rusqlite::Result<u64> {
    let conn = Connection::open_with_flags(stage, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    let measured = transform::notifications::stored_bytes(&conn);
    conn.close().map_err(|(_, e)| e)?;
    measured
}

/// `path` as a read-only SQLite URI, every byte outside the unreserved set
/// percent-encoded.
fn read_only_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?mode=ro");
    uri
}

/// The stage (read-write if `writable`) through one connection, with the
/// live database attached read-only as `live`: its records are read in the
/// stage's own transactions, as one snapshot, and never held whole.
fn open_attached(stage: &Path, database: &Path, writable: bool) -> rusqlite::Result<Connection> {
    let access = if writable { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let conn = Connection::open_with_flags(stage, access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_URI)?;
    conn.busy_timeout(crate::persistence::BUSY_TIMEOUT)?;
    conn.execute("ATTACH DATABASE ?1 AS live", [read_only_uri(database)])?;
    Ok(conn)
}

/// The bytes of the creation generation's representation: 32 lowercase hex
/// digits, as the persistence layer requires of it (`read_generation`) and
/// as the initializer and [`random_hex`]`(16)` write it.
const GENERATION_BYTES: usize = 32;
/// The bytes of the workspace ownership token's representation: 64
/// lowercase hex digits ([`crate::persistence::is_workspace_token`]), as
/// `lower(hex(randomblob(32)))` writes it.
const TOKEN_BYTES: usize = 64;

/// The creation generation's representation.
fn is_generation(value: &str) -> bool {
    crate::persistence::records::OperationId::parse(value).is_some()
}

/// Why a live `app_meta` value cannot be relied on. None is absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unusable {
    Null,
    NotText,
    Oversized,
    Malformed,
}

impl Unusable {
    fn describe(self) -> &'static str {
        match self {
            Unusable::Null => "is NULL",
            Unusable::NotText => "is not stored as text",
            Unusable::Oversized => "is longer than its representation",
            Unusable::Malformed => "is malformed",
        }
    }
}

/// The value of `key` in the attached live database's `app_meta`, read only
/// as TEXT of at most `bytes` octets, the length of its representation,
/// and accepted only in that representation (`canonical`). `None` is
/// absence; any other value is [`Unusable`], never taken for absent.
fn live_meta(conn: &Connection, key: &str, bytes: usize, canonical: fn(&str) -> bool) -> rusqlite::Result<Result<Option<String>, Unusable>> {
    use transform::Meta;
    Ok(match transform::bounded_meta(conn, transform::Schema::Live, key, bytes)? {
        Meta::Absent => Ok(None),
        Meta::Text(value) if canonical(&value) => Ok(Some(value)),
        Meta::Text(_) => Err(Unusable::Malformed),
        Meta::Long => Err(Unusable::Oversized),
        Meta::Null => Err(Unusable::Null),
        Meta::Other(_) => Err(Unusable::NotText),
    })
}

/// The live database's workspace token, or why the workspace ownership
/// cannot be established from it.
fn live_token(conn: &Connection) -> rusqlite::Result<Result<Option<String>, Incompatible>> {
    Ok(live_meta(conn, WORKSPACE_TOKEN_KEY, TOKEN_BYTES, crate::persistence::is_workspace_token)?.map_err(|unusable| {
        Incompatible::Ownership(match unusable {
            Unusable::Null | Unusable::NotText => "the live database's workspace token is not stored as text",
            Unusable::Oversized => "the live database's workspace token is longer than a workspace token",
            Unusable::Malformed => "the live database's workspace token is malformed",
        })
    }))
}

fn open_stage(stage: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(stage, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    conn.busy_timeout(crate::persistence::BUSY_TIMEOUT)?;
    Ok(conn)
}

/// Whether the logical identity standing of `conn`'s own database is
/// `identity` (`None`: absent), read by the identity authority within the
/// identity's representation: an invalid value carries no standing.
fn carries_identity(conn: &Connection, identity: Option<&str>) -> rusqlite::Result<bool> {
    use crate::persistence::identity::{self, Standing};
    Ok(match (identity::read(conn)?, identity) {
        (Ok(Standing::Established(held)), Some(expected)) => held.hex().as_str() == expected,
        (Ok(Standing::Absent), None) => true,
        _ => false,
    })
}

const INTERRUPTED: &str = "interrupted";

/// What every installed database must hold: every required migration, the
/// expected generation and the carried identity.
fn verify_contents(conn: &Connection, generation: &str, identity: Option<&str>) -> Result<(), String> {
    // The ledger is a Backup's and of any length: each required migration is
    // looked up in it rather than the ledger read into memory.
    let unreadable = |e: rusqlite::Error| format!("the migration ledger cannot be read: {e}");
    let malformed: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE typeof(filename) <> 'text')", [], |row| row.get(0))
        .map_err(unreadable)?;
    if malformed {
        return Err("the migration ledger cannot be read: a recorded filename is not text".to_owned());
    }
    let mut recorded = conn.prepare("SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE filename = ?1)").map_err(unreadable)?;
    for name in crate::persistence::initialize::inventory::REQUIRED {
        if !recorded.query_row([name], |row| row.get::<_, bool>(0)).map_err(unreadable)? {
            return Err(format!("the required migration {name} is not recorded"));
        }
    }
    drop(recorded);
    let held = transform::bounded_meta(conn, transform::Schema::Main, GENERATION_KEY, GENERATION_BYTES).map_err(|e| e.to_string())?;
    if held != transform::Meta::Text(generation.to_owned()) {
        return Err("the database does not hold the prepared creation generation".to_owned());
    }
    if !carries_identity(conn, identity).map_err(|e| e.to_string())? {
        return Err("the database does not carry the Backup's logical identity standing".to_owned());
    }
    Ok(())
}

/// Makes the stage one standalone file: a complete checkpoint (no busy
/// result, every WAL frame checkpointed) and the rollback journal, both
/// confirmed; then verifies it (integrity, contents), confirms its
/// connection closed and that no sidecar remains, and synchronizes it. A
/// sidecar is never removed here: after a complete checkpoint, the DELETE
/// journal mode and a clean close none is left, and one that is left may be
/// authoritative, so the stage is refused instead.
fn verify_stage(stage: &Path, generation: &str, identity: Option<&str>, stop: &StopSignal) -> Result<(), String> {
    let mut conn = open_stage(stage).map_err(|e| format!("the stage cannot be opened: {e}"))?;
    let checked = (|| -> Result<(), String> {
        let (busy, log, checkpointed): (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| format!("the stage cannot be checkpointed: {e}"))?;
        if busy != 0 || log != checkpointed {
            return Err(format!("the stage's checkpoint is incomplete (busy {busy}, {checkpointed} of {log} frames)"));
        }
        let mode: String =
            conn.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0)).map_err(|e| format!("the stage's journal mode cannot be set: {e}"))?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(format!("the stage stays in journal mode {mode}"));
        }
        stop.observe(&mut conn).map_err(|e| e.to_string())?;
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0)).map_err(|e| {
            if crate::persistence::is_interruption(&e) { INTERRUPTED.to_owned() } else { format!("the stage's integrity cannot be checked: {e}") }
        })?;
        if integrity != "ok" {
            return Err("the stage failed the SQLite integrity check".to_owned());
        }
        verify_contents(&conn, generation, identity)
    })();
    let closed = conn.close().map_err(|(_, e)| format!("the stage did not close: {e}"));
    checked?;
    closed?;
    for suffix in SIDECARS {
        match present(&with_suffix(stage, suffix)) {
            Ok(false) => {}
            Ok(true) => return Err(format!("the closed stage still has a {suffix} sidecar")),
            Err(e) => return Err(e.to_string()),
        }
    }
    File::open(stage)
        .and_then(|file| file.sync_all())
        .and_then(|()| sync_directory(stage.parent().unwrap_or_else(|| Path::new("/"))))
        .map_err(|e| format!("the stage cannot be synchronized: {e}"))
}

/// Step 17's own verification of the installed file, through a connection
/// that never creates it and is closed before the write owner opens it. The
/// standalone stage was published in the rollback journal; this connection
/// puts it back in WAL mode, which the application keeps every database it
/// opens in and the write owner requires, as the initializer does.
fn verify_installed(database: &Path, prepared: &Prepared) -> Result<(), String> {
    let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|e| format!("the installed database cannot be opened: {e}"))?;
    let checked = (|| -> Result<(), String> {
        conn.busy_timeout(crate::persistence::BUSY_TIMEOUT).map_err(|e| e.to_string())?;
        let journal: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(|e| format!("the installed database's journal mode cannot be set: {e}"))?;
        if !journal.eq_ignore_ascii_case("wal") {
            return Err(format!("the installed database stays in journal mode {journal}"));
        }
        let quick: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0)).map_err(|e| e.to_string())?;
        if quick != "ok" {
            return Err("the installed database failed the SQLite quick check".to_owned());
        }
        verify_contents(&conn, &prepared.generation, prepared.identity.as_deref())
    })();
    let closed = conn.close().map_err(|(_, e)| format!("the verification connection did not close: {e}"));
    checked?;
    closed
}

impl Continuation for Restoring {
    fn kind(&self) -> &'static str {
        crate::backup::KIND
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match &self.state {
                State::Waiting => "waiting",
                State::Refused => "ended",
                State::Preparing(preparing) => match **preparing {
                    Preparing::Copying { .. } => "copying",
                    Preparing::Copied { .. } => "validating",
                    Preparing::Validated { .. } => "migrating",
                    Preparing::Migrated { .. } => "transforming",
                    Preparing::Transformed { .. } => "verifying",
                },
                State::Installing(_) => "retiring",
                State::Ended => "ended",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        // Refused before it reserved anything: its refusal is its outcome,
        // whatever ended its turn.
        if matches!(self.state, State::Refused) {
            return self.end(execution);
        }
        // An installation that began closing the services is never
        // abandoned, whatever completion arrives: it settles within its
        // bound, observing the session's retirement, and only its own
        // outcome tells what it did.
        if matches!(self.state, State::Installing(_)) && !matches!(completion, Completion::Reserved(_) | Completion::Unreservable(_)) {
            let State::Installing(installing) = std::mem::replace(&mut self.state, State::Ended) else { unreachable!() };
            return self.install_step(execution, *installing);
        }
        match completion {
            Completion::Reserved(reservation) if matches!(&self.state, State::Preparing(p) if matches!(**p, Preparing::Copied { .. })) => {
                self.unit = Some(reservation);
                if execution.stop_requested() {
                    return self.stopped(execution);
                }
                let State::Preparing(preparing) = std::mem::replace(&mut self.state, State::Ended) else { unreachable!() };
                self.prepare_step(execution, *preparing)
            }
            Completion::Reserved(mut reservation) if matches!(&self.state, State::Preparing(p) if matches!(**p, Preparing::Migrated { .. })) => {
                let stored = match &self.state {
                    State::Preparing(preparing) => match **preparing {
                        Preparing::Migrated { stored, .. } => stored,
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                // The coverage is released once the transformation ends; the
                // eligibility unit is held on through verification.
                match reservation.split(Resource::Structures, Need::new(0, transform::notifications::demand(stored))) {
                    Ok(transient) => self.transient = Some(transient),
                    Err(_) => return self.stopped_with(execution, "failed", Some("the transformation's coverage was not reserved".to_owned())),
                }
                self.unit = Some(reservation);
                if execution.stop_requested() {
                    return self.stopped(execution);
                }
                let State::Preparing(preparing) = std::mem::replace(&mut self.state, State::Ended) else { unreachable!() };
                self.prepare_step(execution, *preparing)
            }
            Completion::Reserved(reservation) => self.reserved(execution, reservation),
            Completion::Resumed => match std::mem::replace(&mut self.state, State::Ended) {
                State::Preparing(preparing) => {
                    if execution.stop_requested() {
                        self.state = State::Preparing(preparing);
                        return self.stopped(execution);
                    }
                    self.prepare_step(execution, *preparing)
                }
                State::Installing(_) | State::Waiting | State::Refused | State::Ended => {
                    Next::Done(Err("a Restore job resumed with nothing to do".to_owned()))
                }
            },
            Completion::Stopped | Completion::Retired => self.stopped(execution),
            Completion::Unreservable(exhausted) => self.stopped_with(execution, "failed", Some(capacity_failure(exhausted))),
            other => Next::Done(Err(format!("a Restore job waits for no {other:?}"))),
        }
    }
}

impl Restoring {
    /// What this Restore holds of `resource` in every reservation it keeps.
    fn holding(&self, resource: Resource) -> Need {
        [&self.held, &self.retained, &self.unit, &self.transient]
            .into_iter()
            .flatten()
            .fold(Need::default(), |held, reservation| held.plus(reservation.holds(resource)))
    }

    /// Waits for `needs` of `class` while keeping every reservation held now.
    /// The engine judges a wait by its increment alone, so an increment that
    /// fits on its own but never beside what this Restore holds would wait
    /// for capacity only its own holding keeps from it: such a wait ends at
    /// once as failed for its capacity, its stage discarded and everything
    /// released. A wait that only contention keeps waiting stays.
    fn await_beside_holding(self: Box<Self>, execution: &Execution<'_>, class: Class, needs: Vec<(Resource, Need)>) -> Next {
        let beside: Vec<(Resource, Need)> = needs.iter().map(|&(resource, _)| (resource, self.holding(resource))).collect();
        if let Err(exhausted) = execution.satisfiable_beside(class, &needs, &beside) {
            return self.stopped_with(execution, "failed", Some(capacity_failure(exhausted)));
        }
        Next::Await(self, Wait::Reserve { class, needs })
    }

    fn stopped(self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.stopped_with(execution, "stopped", None)
    }

    /// The stage directory of a preparation between its steps.
    fn stage_directory(preparing: Preparing) -> PathBuf {
        match preparing {
            Preparing::Copying { directory, .. }
            | Preparing::Copied { directory, .. }
            | Preparing::Validated { directory, .. }
            | Preparing::Migrated { directory, .. }
            | Preparing::Transformed { directory, .. } => directory,
        }
    }

    fn stopped_with(mut self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, detail: Option<String>) -> Next {
        if let State::Preparing(preparing) = std::mem::replace(&mut self.state, State::Ended) {
            let directory = Restoring::stage_directory(*preparing);
            self.discard(&directory);
        }
        self.outcome.outcome = outcome;
        if let Some(detail) = detail {
            self.outcome.detail = Some(bounded(detail));
        }
        self.end(execution)
    }
}

impl Drop for Restoring {
    /// A preparation's claim ends with its job, however the job ended: after
    /// its stage is removed and its reservations are released, so a later
    /// preparation never meets this one's material or capacity. Its own claim
    /// only: a later preparation's is never released here. A preparation
    /// dropped between its steps (its job never resumed) removes its private
    /// stage first; nothing of the live database is in it.
    fn drop(&mut self) {
        if self.claim == 0 {
            return;
        }
        if let State::Preparing(preparing) = std::mem::replace(&mut self.state, State::Ended) {
            let _ = fs::remove_dir_all(Restoring::stage_directory(*preparing));
        }
        drop(self.transient.take());
        drop(self.unit.take());
        drop(self.retained.take());
        drop(self.held.take());
        self.authority.release_preparation(self.claim);
    }
}
