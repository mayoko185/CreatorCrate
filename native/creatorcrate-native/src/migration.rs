//! The supported migration of an existing installation's application data to
//! the approved application-data storage (NAA-QUAL-D02): by default a
//! Docker-managed named volume, otherwise any storage whose filesystem
//! establishes the capabilities the installation contract relies on.
//!
//! **What moves.** The complete installation root, `APP_DATA_ROOT`, as one
//! unit: the application database with its write-ahead log, the independent
//! authentication storage and its lifecycle evidence, the protected
//! retirement namespace with its retained recovery and retirement records, the
//! outgoing implementation's authentication files of an unconverted
//! installation, Backup storage, previews, managed assets and every other
//! entry. Only the database's WAL shared-memory index is left behind (SQLite
//! rebuilds it). Projects (`PROJECTS_ROOT`), independent recovery exports and
//! the deployment itself are outside the operation. Nothing is generated,
//! enrolled, converted or repaired: the destination holds exactly what the
//! source held, and every identity (installation, authentication store,
//! pepper binding, logical application database identity, creation
//! generation, workspace binding) travels inside the copied contents. Device
//! and inode numbers do not travel; nothing relies on them across
//! invocations (NAA-WP7-C-D11.2).
//!
//! **Who may move it.** Only an installation whose standing is settled:
//! native authentication established, or the outgoing implementation's
//! authentication awaiting conversion. Interrupted preparations,
//! reconstructions and replacements, damaged, foreign, mismatched or retired
//! authority and ambiguous standing are refused unchanged; they are settled
//! by their own commands first.
//!
//! **Exclusion.** The source installation's ownership (M1) is acquired before
//! anything is examined and held until the very end, so no cooperating
//! executable changes it meanwhile. The outgoing Node.js implementation takes
//! no part in ownership, so the operator confirms, as for conversion
//! (MS-DEP04-R1), that the outgoing deployment has terminated, that its
//! restart is prevented and that the installation is exclusively available;
//! the supplementary foreign-holder probe checks the application database
//! before and after the copy. The source tree is never written. Its
//! application database is never opened through SQLite: its files are read
//! as bytes, so no journal is rolled back, no log checkpointed and no shared
//! memory created. Its authentication standing is examined through SQLite
//! strictly read-only ([`Installation::inspect_only`]). Every source
//! object's identity, size and change time must be the same at the end of
//! the copy as when it was inventoried, or nothing is published.
//!
//! **Publication.** The destination installation root must not exist. The
//! copy is staged in a work directory beside it on the destination storage,
//! `.<name>.migration/installation`, owned (M1) by this process and
//! identified by its record. The destination's capabilities are established
//! there before anything is copied: not network storage, which never holds
//! the application database, enough space and inodes, and working `renameat2`
//! `RENAME_NOREPLACE` and `RENAME_EXCHANGE`. Every staged file is
//! synchronized, read back and compared with the digest of the source bytes;
//! the staged installation is then examined as ordinary startup examines it
//! (the same standing and identities; established authority opened and its
//! pepper binding checked; the application database checked for integrity,
//! its logical identity read, its log consolidated and its connection closed
//! checked). Only then is the publication committed: a durable, nonsecret
//! record beside the work directory, `.<name>.migration-publication.json`,
//! binding the source, the destination and the database location to the
//! expected standing and identities, the expected logical database identity,
//! the content of the source as copied and the content of the final
//! examined staged installation (every object's path, type, mode and size,
//! every file's SHA-256, in one digest). The staged root is then published
//! at the destination in one no-replace rename, which can never overwrite
//! anything: before it the destination does not exist, after it the
//! destination is complete. A partial destination never exists under the
//! destination's name, so no startup can mistake it for an installation or
//! initialize replacement state over it.
//!
//! **Completion.** A published destination is recognized as this
//! migration's only through its commitment, and only under its own
//! ownership (M1), held until its cleanup ends: the standing and identities
//! committed; no log, shared memory or rollback journal beside its
//! application database; no foreign holder of that database; every byte the
//! committed content (identities alone never tell an exact or later-changed
//! copy apart, NAA-WP7-C-D11.6); after an interruption, the source still the
//! content committed. Only then is anything opened through SQLite: the
//! database checked for integrity, its logical identity compared and its
//! closure checked, established authority opened and closed, and the
//! content checked again unchanged. The publication is made durable, the
//! work directory removed, and the commitment removed last: its removal is
//! the completion.
//!
//! **Failure and retry.** Every failure before publication leaves the source
//! as it was and the destination absent. The staged copy and any commitment
//! are discarded where possible (the commitment first); whatever an
//! interruption leaves is in the identified work directory, and running the
//! same command again discards an incomplete or committed but unpublished
//! staging and starts over, or, with a commitment and a published
//! destination, verifies and completes it as above. An existing destination
//! without this migration's commitment is never adopted, whatever lies in
//! the work directory beside it, and no record is ever written beside an
//! existing destination: it is refused, and the destination, the work
//! directory and any commitment are left as they are. A destination that
//! does not verify is refused unchanged for the operator's disposition. The
//! original installation is never deleted or changed: after a successful
//! migration it remains a complete copy whose identities are the
//! destination's own, so it must never be started again beside the
//! destination; its disposal, and any return to it, are the operator's
//! decision, which no approved policy yet governs.

use std::ffi::{CStr, CString, OsStr};
use std::fmt;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use crate::authentication::conversion::ConversionError;
use crate::authentication::handoff::Affirmation;
use crate::authentication::{AuthError, Identity, Installation, ManagedPath, Standing};
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::persistence::identity::{self as database_identity, DatabaseIdentity};

/// The work directory's record: identifies the directory as this command's
/// for exactly one source and destination.
const RECORD: &str = "migration.json";
const RECORD_FORMAT: &str = "creatorcrate-installation-migration";
const RECORD_VERSION: u64 = 1;
/// The publication commitment, beside the work directory in the
/// destination's containing directory, so that removing it is the one step
/// that ends the migration's recognition of the destination.
const COMMITMENT_FORMAT: &str = "creatorcrate-installation-migration-publication";
const COMMITMENT_VERSION: u64 = 1;
const COMMITMENT_SUFFIX: &[u8] = b".migration-publication.json";
/// The commitment while it is written and synchronized, inside the work
/// directory, before its no-replace rename beside it.
const PENDING: &str = "publication.pending";
/// Records are small; anything larger is not one.
const RECORD_LIMIT: u64 = 64 * 1024;
/// The staged installation root inside the work directory.
const STAGED: &str = "installation";
/// The capability probe's objects inside the work directory.
const PROBES: [&str; 3] = ["probe-a", "probe-b", "probe-c"];
/// The objects the migration itself creates on the destination storage
/// beyond the copied inventory while the staged copy is examined: the
/// pending commitment, the database's WAL shared-memory index and the
/// authentication store's rollback journal.
const CREATED_OBJECTS: u64 = 3;
const WORK_MODE: u32 = 0o700;
/// The deepest directory nesting copied; a deeper tree is refused rather
/// than recursed without bound.
const DEPTH_LIMIT: usize = 64;
const CHUNK: usize = 1 << 20;

const SMB2_MAGIC: u64 = 0xFE53_4D42;
const CIFS_MAGIC: u64 = 0xFF53_4D42;
const NFS_MAGIC: u64 = 0x6969;

/// What the operator asks for: the existing installation root `source`, the
/// new installation root `destination` (the deployment's configured
/// `APP_DATA_ROOT`), the application database's location relative to an
/// installation root (`DATABASE_PATH` within `APP_DATA_ROOT`), the projects
/// root, which stays where it is, and the destination's configured storage
/// locations as the deployment configures them.
pub(crate) struct Request<'a> {
    pub(crate) source: &'a Path,
    pub(crate) destination: &'a Path,
    pub(crate) database: &'a Path,
    pub(crate) projects: &'a Path,
    pub(crate) configured: &'a [ManagedPath],
    pub(crate) affirmation: Affirmation,
}

/// How far the migration got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) enum Progress {
    /// Nothing was created at the destination.
    #[default]
    Unchanged,
    /// A work directory exists (staging, possibly incomplete or committed
    /// but unpublished); nothing of this migration was published.
    Staged,
    /// The destination installation was published, or a durable commitment
    /// says it was; its verification or cleanup did not complete.
    Published,
    /// Published and verified; the work directory and the commitment
    /// removed.
    Completed,
}

impl Progress {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Progress::Unchanged => "unchanged",
            Progress::Staged => "staged",
            Progress::Published => "published",
            Progress::Completed => "completed",
        }
    }
}

/// What an earlier attempt left and this one did with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Resumed {
    #[default]
    Fresh,
    /// An incomplete, or committed but unpublished, staging was discarded
    /// and the migration started over.
    StagingDiscarded,
    /// An earlier attempt had committed and published; this one verified
    /// the destination against the commitment and completed the cleanup.
    PublicationCompleted,
}

impl Resumed {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Resumed::Fresh => "fresh",
            Resumed::StagingDiscarded => "incomplete-staging-discarded",
            Resumed::PublicationCompleted => "earlier-publication-completed",
        }
    }
}

/// The work directory at the end of the attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Work {
    #[default]
    None,
    Removed,
    Retained,
}

impl Work {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Work::None => "none",
            Work::Removed => "removed",
            Work::Retained => "retained",
        }
    }
}

/// What the copied tree holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub(crate) directories: u64,
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

/// The logical application database identity the destination holds, read
/// from the migrated database itself (never generated or enrolled here).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DatabaseStanding {
    Established(DatabaseIdentity),
    Absent,
    /// The value under the identity key is not canonical; carried unchanged.
    Invalid,
}

/// The source's settled standing, which the destination must equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Established { installation: Identity, store: Identity },
    Unconverted,
    UnexaminedLegacy,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Established { .. } => "established",
            Kind::Unconverted => "unconverted",
            Kind::UnexaminedLegacy => "unexamined-legacy",
        }
    }

    fn of(standing: &Standing) -> Option<Kind> {
        match standing {
            Standing::Established { installation, store } => Some(Kind::Established { installation: *installation, store: *store }),
            Standing::Unconverted => Some(Kind::Unconverted),
            Standing::UnexaminedLegacy => Some(Kind::UnexaminedLegacy),
            _ => None,
        }
    }
}

/// Why the migration did not complete. Names objects by their path relative
/// to an installation root, never contents.
#[derive(Debug)]
pub(crate) enum Failure {
    /// A root, the database location or the projects root is unusable for
    /// this migration (the explanation says which).
    Location(String),
    /// The destination already exists: nothing is merged or overwritten.
    DestinationExists,
    /// The destination exists beside a work directory, and no commitment of
    /// this migration's publication exists: it is not adopted.
    DestinationUncommitted,
    /// The publication commitment beside the destination is unreadable or
    /// another migration's.
    CommitmentUnidentified,
    /// The commitment and what lies beside it are not a state any attempt
    /// of this command leaves (the explanation says which).
    PublicationEvidence(String),
    SourceOwnership(AuthError),
    /// The source's standing is not one a migration moves.
    SourceStanding(String),
    SourceHolder(ConversionError),
    SourceDatabase(String),
    /// An object a migration does not copy (a symbolic link, device, FIFO or
    /// socket), or a tree deeper than the copy follows.
    SourceObject { path: String, what: &'static str },
    SourceAccess { path: String, errno: Errno },
    /// A source object changed while it was being migrated.
    SourceChanged(String),
    /// Another migration owns the work directory.
    WorkContended,
    /// The work directory is not this migration's (another or no record).
    WorkUnidentified,
    Work(Errno),
    /// The destination is network storage, where the application database
    /// never lives.
    NetworkStorage(u64),
    /// A filesystem capability the installation relies on is not established
    /// at the destination.
    Capability { primitive: &'static str, errno: Option<Errno> },
    Space { needed: u64, available: u64 },
    Inodes { needed: u64, available: u64 },
    Copy { path: String, errno: Errno },
    /// A staged object does not equal its source.
    Corrupted(String),
    /// The staged or published installation is not what the source was.
    DestinationStanding(String),
    DestinationDatabase(String),
    DestinationAuthentication(AuthError),
    /// The no-replace publication was refused; nothing was replaced.
    Publication(Errno),
    /// The publication happened; its durability is not confirmed.
    PublicationUncertain(Errno),
    /// The published destination's ownership could not be acquired.
    DestinationOwnership(AuthError),
    /// The published installation could not be verified.
    Verification(String),
    /// The source is no longer the content the commitment records.
    SourceDiverged,
    Cleanup(Errno),
    /// Everything completed but the checked settlement of the destination's
    /// custody.
    DestinationCustody(String),
    #[cfg(test)]
    Interrupted(Stop),
}

impl Failure {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Failure::Location(_) => "location",
            Failure::DestinationExists => "destination-exists",
            Failure::DestinationUncommitted => "destination-uncommitted",
            Failure::CommitmentUnidentified => "publication-commitment-unidentified",
            Failure::PublicationEvidence(_) => "publication-evidence-inconsistent",
            Failure::SourceOwnership(_) => "source-ownership",
            Failure::SourceStanding(_) => "source-standing",
            Failure::SourceHolder(_) => "source-holder",
            Failure::SourceDatabase(_) => "source-database",
            Failure::SourceObject { .. } => "source-object",
            Failure::SourceAccess { .. } => "source-access",
            Failure::SourceChanged(_) => "source-changed",
            Failure::WorkContended => "migration-in-progress",
            Failure::WorkUnidentified => "work-directory-unidentified",
            Failure::Work(_) => "work-directory",
            Failure::NetworkStorage(_) => "network-storage",
            Failure::Capability { .. } => "capability",
            Failure::Space { .. } => "space",
            Failure::Inodes { .. } => "inodes",
            Failure::Copy { .. } => "copy",
            Failure::Corrupted(_) => "staged-copy-differs",
            Failure::DestinationStanding(_) => "destination-standing",
            Failure::DestinationDatabase(_) => "destination-database",
            Failure::DestinationAuthentication(_) => "destination-authentication",
            Failure::Publication(_) => "publication",
            Failure::PublicationUncertain(_) => "publication-uncertain",
            Failure::DestinationOwnership(_) => "destination-ownership",
            Failure::Verification(_) => "verification",
            Failure::SourceDiverged => "source-changed-after-commitment",
            Failure::Cleanup(_) => "cleanup",
            Failure::DestinationCustody(_) => "destination-custody",
            #[cfg(test)]
            Failure::Interrupted(_) => "interrupted",
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Location(detail) => f.write_str(detail),
            Failure::DestinationExists => f.write_str(
                "the destination installation root already exists; a migration publishes only a new one and never merges into or replaces existing storage",
            ),
            Failure::DestinationUncommitted => f.write_str(
                "the destination installation root exists beside this migration's work directory, but no durable commitment of this migration's publication exists, so it is not this migration's publication; it is not adopted, and the destination and the work directory are left unchanged",
            ),
            Failure::CommitmentUnidentified => f.write_str(
                "the publication commitment beside the destination is not this migration's (unreadable, or for another source, destination or database location); it and the destination are left unchanged",
            ),
            Failure::PublicationEvidence(detail) => {
                write!(f, "the migration's publication evidence is inconsistent: {detail}; nothing was changed")
            }
            Failure::SourceOwnership(error) => write!(f, "the source installation cannot be owned: {error}"),
            Failure::SourceStanding(standing) => write!(
                f,
                "the source installation is {standing}; only an established installation or one awaiting conversion is migrated, so settle it first with the command its standing names"
            ),
            Failure::SourceHolder(error) => write!(f, "the source application database is not exclusively available: {error}"),
            Failure::SourceDatabase(detail) => write!(f, "the source application database is not settled: {detail}"),
            Failure::SourceObject { path, what } => write!(f, "the source holds {what} at {path}, which a migration does not copy"),
            Failure::SourceAccess { path, errno } => write!(f, "the source object {path} could not be read: {errno}"),
            Failure::SourceChanged(path) => write!(f, "the source object {path} changed during the migration, so the copy is not a consistent one"),
            Failure::WorkContended => f.write_str("another migration to this destination is in progress (its work directory is owned)"),
            Failure::WorkUnidentified => f.write_str(
                "the work directory beside the destination is not this migration's (no record, or one for another source or destination); it is left unchanged",
            ),
            Failure::Work(errno) => write!(f, "the work directory beside the destination is unusable: {errno}"),
            Failure::NetworkStorage(magic) => write!(
                f,
                "the destination is network storage (statfs f_type 0x{magic:x}); the application database never lives on network storage"
            ),
            Failure::Capability { primitive, errno: Some(errno) } => {
                write!(f, "the destination filesystem does not establish {primitive}: {errno}")
            }
            Failure::Capability { primitive, errno: None } => {
                write!(f, "the destination filesystem does not establish {primitive}: it did not behave as required")
            }
            Failure::Space { needed, available } => {
                write!(f, "the destination has {available} bytes available, and the installation needs {needed}")
            }
            Failure::Inodes { needed, available } => {
                write!(f, "the destination has {available} inodes available, and the installation needs {needed}")
            }
            Failure::Copy { path, errno } => write!(f, "{path} could not be copied to the destination: {errno}"),
            Failure::Corrupted(path) => write!(f, "the staged copy of {path} does not equal its source"),
            Failure::DestinationStanding(detail) => write!(f, "the staged installation is not the source installation: {detail}"),
            Failure::DestinationDatabase(detail) => write!(f, "the staged application database is not usable: {detail}"),
            Failure::DestinationAuthentication(error) => {
                write!(f, "the staged authentication authority is not admitted as ordinary startup admits it: {error}")
            }
            Failure::Publication(errno) => write!(f, "the staged installation could not be published without replacement: {errno}"),
            Failure::PublicationUncertain(errno) => {
                write!(f, "the installation was published, but its durability is not confirmed: {errno}")
            }
            Failure::DestinationOwnership(error) => {
                write!(f, "the published installation's ownership was not acquired, so it was not examined: {error}")
            }
            Failure::Verification(detail) => {
                write!(f, "the published installation is not verified as this migration's committed publication: {detail}")
            }
            Failure::SourceDiverged => f.write_str(
                "the existing installation is no longer the content this migration copied and committed, so the published installation no longer corresponds to it",
            ),
            Failure::Cleanup(errno) => write!(f, "the migration's work directory or publication commitment could not be removed: {errno}"),
            Failure::DestinationCustody(error) => write!(f, "the published installation's custody was not settled: {error}"),
            #[cfg(test)]
            Failure::Interrupted(stop) => write!(f, "simulated interruption at {stop:?}"),
        }
    }
}

/// What a migration attempt established, nothing secret.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub(crate) kind: Option<Kind>,
    pub(crate) database: Option<DatabaseStanding>,
    pub(crate) totals: Totals,
    /// The destination filesystem's statfs magic.
    pub(crate) filesystem: Option<u64>,
    pub(crate) progress: Progress,
    pub(crate) resumed: Resumed,
    pub(crate) work: Work,
    /// The source was confirmed unchanged at the end of the copy.
    pub(crate) source_unchanged: bool,
    /// The source installation's ownership: released only after the checked
    /// settlement of its custody, which is attempted last.
    pub(crate) source: Custody,
    /// The published destination's ownership, held from before its
    /// verification until after its cleanup.
    pub(crate) destination: Custody,
    /// Why the operation itself did not complete; a custody that did not
    /// settle is reported beside it, never in its place.
    pub(crate) failure: Option<Failure>,
}

/// An installation's ownership at the end of the attempt.
#[derive(Debug, Default, PartialEq)]
pub(crate) enum Custody {
    /// Never acquired by this attempt.
    #[default]
    NotAcquired,
    /// Released after the checked settlement of its custody.
    Released,
    /// Its custody did not settle: the owner keeps it, and its ownership,
    /// until this process ends.
    Retained(AuthError),
}

impl Custody {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Custody::NotAcquired => "not-acquired",
            Custody::Released => "released",
            Custody::Retained(_) => "retained",
        }
    }
}

/// Settles `installation`'s custody and releases it; whatever does not
/// settle stays in its owner's custody (its drop), with its ownership.
fn settle(installation: Installation, party: Party) -> Custody {
    #[cfg(test)]
    if hooks::take_release_failure(party) {
        hooks::retain(installation);
        return Custody::Retained(AuthError::ProbeCustody(Errno::BUSY));
    }
    let _ = party;
    match installation.release() {
        Ok(()) => Custody::Released,
        Err((_unsettled, error)) => Custody::Retained(error),
    }
}

/// Whose ownership a settlement concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Party {
    Source,
    Destination,
}

/// Interruption points of the fault-injection tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    AfterRecord,
    DuringCopy,
    AfterCopy,
    BeforePublication,
    /// The commitment is durable; nothing is published yet.
    AfterCommitment,
    AfterPublication,
    /// A failed attempt's staging is removed; its work directory is not.
    DuringDiscard,
    /// The work directory is removed; the commitment is not.
    DuringCleanup,
}

fn point(stop: Stop) -> Result<(), Failure> {
    #[cfg(test)]
    if hooks::take_stop(stop) {
        return Err(Failure::Interrupted(stop));
    }
    #[cfg(test)]
    hooks::run(stop);
    let _ = stop;
    Ok(())
}

/// Fails a synchronization the tests name ([`hooks::fail`]) as the storage
/// would.
fn synchronize(fd: impl AsFd, fault: Fault) -> Result<(), Errno> {
    #[cfg(test)]
    if hooks::take_fault(fault) {
        return Err(Errno::IO);
    }
    let _ = fault;
    rustix::fs::fsync(fd)
}

/// Synchronizations the fault-injection tests can fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The containing directory's, after the publication's rename.
    Publication,
    /// The containing directory's, before the commitment is removed.
    Completion,
}

/// Test-only interruptions and actions at the migration's [`Stop`] points,
/// synchronization faults and unsettled custody.
#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::{Cell, RefCell};

    use super::{Fault, Party, Stop};
    use crate::authentication::Installation;

    thread_local! {
        static STOP: Cell<Option<Stop>> = const { Cell::new(None) };
        static ACTION: RefCell<Option<(Stop, Box<dyn FnOnce()>)>> = const { RefCell::new(None) };
        static FAULT: Cell<Option<Fault>> = const { Cell::new(None) };
        static RELEASE: Cell<Option<Party>> = const { Cell::new(None) };
        static RETAINED: RefCell<Vec<Installation>> = const { RefCell::new(Vec::new()) };
    }

    /// The next migration on this thread fails synchronization `fault` once.
    pub(crate) fn fail(fault: Fault) {
        FAULT.with(|armed| armed.set(Some(fault)));
    }

    pub(super) fn take_fault(fault: Fault) -> bool {
        FAULT.with(|armed| {
            let hit = armed.get() == Some(fault);
            if hit {
                armed.set(None);
            }
            hit
        })
    }

    /// The next migration on this thread finds `party`'s custody unsettled
    /// at its release: the owner is kept, still owning the installation, as
    /// an unsettled owner is ([`retained`]).
    pub(crate) fn fail_release(party: Party) {
        RELEASE.with(|armed| armed.set(Some(party)));
    }

    pub(super) fn take_release_failure(party: Party) -> bool {
        RELEASE.with(|armed| {
            let hit = armed.get() == Some(party);
            if hit {
                armed.set(None);
            }
            hit
        })
    }

    pub(super) fn retain(installation: Installation) {
        RETAINED.with(|kept| kept.borrow_mut().push(installation));
    }

    /// The owners kept by [`fail_release`], for the test to release.
    pub(crate) fn retained() -> Vec<Installation> {
        RETAINED.with(|kept| std::mem::take(&mut *kept.borrow_mut()))
    }

    /// The next migration on this thread stops at `stop` as an interruption
    /// would: nothing after it runs, nothing is discarded.
    pub(crate) fn stop_at(stop: Stop) {
        STOP.with(|armed| armed.set(Some(stop)));
    }

    /// The next migration on this thread runs `action` once at `stop`.
    pub(crate) fn at(stop: Stop, action: impl FnOnce() + 'static) {
        ACTION.with(|armed| *armed.borrow_mut() = Some((stop, Box::new(action))));
    }

    pub(crate) fn clear() {
        STOP.with(|armed| armed.set(None));
        ACTION.with(|armed| *armed.borrow_mut() = None);
        FAULT.with(|armed| armed.set(None));
        RELEASE.with(|armed| armed.set(None));
    }

    pub(super) fn take_stop(stop: Stop) -> bool {
        STOP.with(|armed| {
            let hit = armed.get() == Some(stop);
            if hit {
                armed.set(None);
            }
            hit
        })
    }

    pub(super) fn run(stop: Stop) {
        let action = ACTION.with(|armed| {
            let mut armed = armed.borrow_mut();
            match armed.take() {
                Some((at, action)) if at == stop => Some(action),
                other => {
                    *armed = other;
                    None
                }
            }
        });
        if let Some(action) = action {
            action();
        }
    }
}

/// One object of an installation tree, relative to its root.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    path: PathBuf,
    directory: bool,
    mode: u32,
    size: u64,
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Entry {
    fn display(&self) -> String {
        display(&self.path)
    }
}

fn display(path: &Path) -> String {
    if path.as_os_str().is_empty() { ".".to_owned() } else { path.to_string_lossy().chars().take(512).collect() }
}

/// `path` as a lexically normal absolute path: `.` removed and `..` applied.
fn lexical(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// Whether either of two absolute paths lies within the other.
fn overlapping(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The absolute lexical `path` as the filesystem resolves it: its deepest
/// existing ancestor (itself, when it exists) canonicalized, symbolic links
/// and aliases included, with the rest of the path appended.
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canonical) => return Ok(rest.iter().rev().fold(canonical, |path, name| path.join(name))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return Ok(path.to_owned()),
        }
    }
}

/// `paths` with every location within `from` moved to the same place within
/// `to`; others (the projects root, the temporary directory) unchanged.
fn rebased(paths: &[ManagedPath], from: &Path, to: &Path) -> Vec<ManagedPath> {
    paths
        .iter()
        .map(|managed| ManagedPath {
            role: managed.role,
            path: match managed.path.strip_prefix(from) {
                Ok(rest) => to.join(rest),
                Err(_) => managed.path.clone(),
            },
        })
        .collect()
}

/// The migration's validated locations.
struct Plan {
    source: PathBuf,
    destination: PathBuf,
    parent: PathBuf,
    name: CString,
    work: CString,
    commitment: CString,
    database: PathBuf,
    source_paths: Vec<ManagedPath>,
    destination_paths: Vec<ManagedPath>,
}

fn plan(request: &Request<'_>) -> Result<Plan, Failure> {
    let location = |detail: &str| Failure::Location(detail.to_owned());
    let (Some(source), Some(destination)) = (lexical(request.source), lexical(request.destination)) else {
        return Err(location("the source and destination installation roots must be absolute"));
    };
    let projects = lexical(request.projects).ok_or_else(|| location("the projects root must be absolute"))?;
    if request.database.is_absolute()
        || request.database.as_os_str().is_empty()
        || !request.database.components().all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(location("the application database must be a location within the installation root (DATABASE_PATH within APP_DATA_ROOT)"));
    }
    let (Some(parent), Some(name)) = (destination.parent(), destination.file_name()) else {
        return Err(location("the destination installation root must be a new directory within an existing one"));
    };
    let canonical_parent = std::fs::canonicalize(parent).map_err(|error| {
        Failure::Location(format!(
            "the destination's containing directory {} is not usable: {}",
            parent.display(),
            Errno::from_io_error(&error).unwrap_or(Errno::IO)
        ))
    })?;
    let canonical_source = std::fs::canonicalize(&source).map_err(|error| {
        Failure::SourceOwnership(AuthError::Access {
            object: crate::authentication::Object::Root,
            errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
        })
    })?;
    let canonical_destination = canonical_parent.join(name);
    if overlapping(&source, &destination) || overlapping(&canonical_source, &canonical_destination) {
        return Err(location("the source and destination installation roots must be distinct, neither within the other"));
    }
    // An existing projects root, or an existing directory on its path, may be
    // an alias (a symbolic link or another mount of the same directory): it is
    // compared as the filesystem resolves it as well as lexically.
    let resolved_projects = resolved(&projects).map_err(|error| {
        Failure::Location(format!(
            "the projects root {} could not be resolved: {}",
            projects.display(),
            Errno::from_io_error(&error).unwrap_or(Errno::IO)
        ))
    })?;
    for root in [&source, &destination, &canonical_source, &canonical_destination] {
        if overlapping(&projects, root) || overlapping(&resolved_projects, root) {
            return Err(location("the projects root must stay outside both installation roots: project storage is not application data and is not moved"));
        }
    }
    let name_bytes = name.as_bytes();
    let work = [b".".as_slice(), name_bytes, b".migration".as_slice()].concat();
    let commitment = [b".".as_slice(), name_bytes, COMMITMENT_SUFFIX].concat();
    let (Ok(name), Ok(work), Ok(commitment)) = (CString::new(name_bytes), CString::new(work), CString::new(commitment)) else {
        return Err(location("the destination name is not a usable file name"));
    };
    let source_paths = rebased(request.configured, &destination, &source);
    Ok(Plan {
        database: request.database.to_owned(),
        source_paths,
        destination_paths: request.configured.to_vec(),
        parent: canonical_parent,
        name,
        work,
        commitment,
        source,
        destination,
    })
}

/// Migrates the installation `request.source` to `request.destination` (see
/// the module documentation). The report says how far it got; a failure
/// before publication leaves the destination absent and the source as it
/// was.
pub(crate) fn migrate(request: Request<'_>) -> Report {
    let mut report = Report::default();
    let plan = match plan(&request) {
        Ok(plan) => plan,
        Err(failure) => {
            report.failure = Some(failure);
            return report;
        }
    };
    // The source is owned first and released last, after everything else.
    let installation = match Installation::establish(&plan.source, &plan.source_paths) {
        Ok(installation) => installation,
        Err(error) => {
            report.failure = Some(Failure::SourceOwnership(error));
            return report;
        }
    };
    installation.inspect_only(true);
    // The affirmation is the operator's precondition for the whole attempt
    // (MS-DEP04-R1), as for conversion; nothing here verifies more of it.
    let Request { affirmation: _affirmed, .. } = request;
    let outcome = migrate_owned(&plan, &installation, &mut report);
    if let Err(failure) = outcome {
        report.failure = Some(failure);
    }
    report.source = settle(installation, Party::Source);
    report
}

fn migrate_owned(plan: &Plan, source: &Installation, report: &mut Report) -> Result<(), Failure> {
    let kind = match source.standing() {
        Ok(standing) => Kind::of(&standing).ok_or_else(|| Failure::SourceStanding(standing_text(&standing)))?,
        Err(error) => return Err(Failure::SourceOwnership(error)),
    };
    report.kind = Some(kind);
    let source_database = plan.source.join(&plan.database);
    source.refuse_foreign_database_holders(&source_database).map_err(Failure::SourceHolder)?;
    let source_root = open_root(&plan.source).map_err(|errno| Failure::SourceAccess { path: ".".to_owned(), errno })?;
    let excluded = [plan.database.as_os_str().as_bytes(), b"-shm"].concat();
    let excluded = PathBuf::from(OsStr::from_bytes(&excluded));
    let journal = PathBuf::from(OsStr::from_bytes(&[plan.database.as_os_str().as_bytes(), b"-journal"].concat()));
    let inventory = inventory_of(&source_root, Some(&excluded))?;
    match inventory.iter().find(|entry| entry.path == plan.database) {
        Some(entry) if !entry.directory => {}
        Some(_) => return Err(Failure::SourceDatabase("its location is a directory".to_owned())),
        None => return Err(Failure::SourceDatabase("it does not exist".to_owned())),
    }
    if inventory.iter().any(|entry| entry.path == journal) {
        return Err(Failure::SourceDatabase(
            "a rollback journal lies beside the write-ahead-logged database; start and stop the original deployment cleanly first".to_owned(),
        ));
    }
    report.totals = totals(&inventory);

    let source = Source { installation: source, root: &source_root, inventory: &inventory, excluded: &excluded, kind };

    let parent = open_root(&plan.parent).map_err(|errno| Failure::Location(format!("the destination's containing directory is not usable: {errno}")))?;
    let commitment = read_commitment(&parent, plan)?;
    let destination_exists = exists(&parent, &plan.name).map_err(Failure::Work)?;
    let work_exists = exists(&parent, &plan.work).map_err(Failure::Work)?;
    match (destination_exists, commitment) {
        // Only this migration's durable commitment makes an existing
        // destination this migration's publication. Without one, whatever
        // lies in a work directory beside it (a record written before any
        // staging, an interrupted discard, nothing at all) is no evidence of
        // a publication: refused, nothing written.
        (true, None) if work_exists => Err(Failure::DestinationUncommitted),
        (true, None) => Err(Failure::DestinationExists),
        (true, Some(commitment)) => {
            report.progress = Progress::Published;
            report.resumed = Resumed::PublicationCompleted;
            let work = if work_exists {
                let work = take_over(plan, &parent, Adoption::Never)?;
                report.work = Work::Retained;
                if exists(&work.0, STAGED).map_err(Failure::Work)? {
                    // Publication moves the staging; one still in place was
                    // never published, so the destination is not the
                    // committed publication (a failed publication whose
                    // commitment could not be withdrawn).
                    report.progress = Progress::Staged;
                    return Err(Failure::PublicationEvidence(
                        "a staged installation lies beside both a commitment and an existing destination, so that destination is not this migration's publication".to_owned(),
                    ));
                }
                Some(work)
            } else {
                None
            };
            let work = work.as_ref().map(|(work, _ownership)| work);
            complete(plan, &parent, work, &commitment, &source, Recognition::Resumed, report)
        }
        (false, Some(_)) => {
            if !work_exists {
                report.progress = Progress::Published;
                return Err(Failure::PublicationEvidence(
                    "a publication commitment exists, but neither its destination nor its staging does".to_owned(),
                ));
            }
            let (work, _work_ownership) = take_over(plan, &parent, Adoption::Never)?;
            report.progress = Progress::Staged;
            report.work = Work::Retained;
            if !exists(&work, STAGED).map_err(Failure::Work)? {
                report.progress = Progress::Published;
                return Err(Failure::PublicationEvidence(
                    "a publication commitment exists, but neither its destination nor its staging does".to_owned(),
                ));
            }
            // Committed, never published: the destination does not exist and
            // the staging the rename would have moved is still in place. The
            // commitment is withdrawn before the staging is discarded, so no
            // commitment is ever left without its staging or destination.
            withdraw(&parent, plan).map_err(Failure::Work)?;
            stage_and_publish(plan, &source, &parent, &work, report)
        }
        (false, None) => {
            let (work, _work_ownership) = work_directory(plan, &parent, work_exists, report)?;
            stage_and_publish(plan, &source, &parent, &work, report)
        }
    }
}

/// The owned source and what was established of it.
struct Source<'a> {
    installation: &'a Installation,
    root: &'a OwnedFd,
    inventory: &'a [Entry],
    excluded: &'a Path,
    kind: Kind,
}

/// Stages a fresh copy (discarding an earlier staging), commits it,
/// publishes it and completes the publication. Owns the work directory.
fn stage_and_publish(plan: &Plan, source: &Source<'_>, parent: &OwnedFd, work: &OwnedFd, report: &mut Report) -> Result<(), Failure> {
    if exists(work, STAGED).map_err(Failure::Work)? {
        remove_tree(work, STAGED).map_err(Failure::Work)?;
        rustix::fs::fsync(work).map_err(Failure::Work)?;
        report.resumed = Resumed::StagingDiscarded;
    }
    report.progress = Progress::Staged;
    let mut committed = false;
    let staged = stage(plan, source, work, report).and_then(|(database, commitment, published)| {
        commit(plan, parent, work, &commitment, &mut committed)?;
        point(Stop::AfterCommitment)?;
        Ok((database, commitment, published))
    });
    let (database, commitment, published) = match staged {
        Ok(staged) => staged,
        Err(failure) => {
            discard(parent, plan, work, committed, &failure, report);
            return Err(failure);
        }
    };
    // Published from here on: nothing after this point discards anything.
    match publish(plan, parent, work) {
        Ok(()) => {}
        Err(failure @ Failure::Publication(_)) => {
            discard(parent, plan, work, committed, &failure, report);
            return Err(failure);
        }
        Err(failure) => {
            report.progress = Progress::Published;
            report.work = Work::Retained;
            return Err(failure);
        }
    }
    report.progress = Progress::Published;
    report.database = Some(database);
    point(Stop::AfterPublication)?;
    complete(plan, parent, Some(work), &commitment, source, Recognition::Published(&published), report)
}

fn standing_text(standing: &Standing) -> String {
    let name = match standing {
        Standing::Absent => "absent (no installation exists there)",
        Standing::Unconverted => "unconverted",
        Standing::UnexaminedLegacy => "unexamined legacy",
        Standing::Ambiguous(_) => "ambiguous",
        Standing::InterruptedPreparation(_) => "an interrupted initialization or conversion",
        Standing::Established { .. } => "established",
        Standing::AuthorityLost { .. } => "authority lost",
        Standing::ForeignStore => "holding a foreign store",
        Standing::MismatchedStore => "holding a mismatched store",
        Standing::RetiredStore => "holding a retired store",
        Standing::MismatchedPepper => "holding a mismatched pepper",
        Standing::InterruptedReconstruction => "an interrupted reconstruction",
        Standing::InterruptedPepperReplacement => "an interrupted pepper replacement",
    };
    name.to_owned()
}

fn open_root(path: &Path) -> Result<OwnedFd, Errno> {
    rustix::fs::open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
}

fn open_directory(dir: impl AsFd, name: &CStr) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
}

fn exists(dir: impl AsFd, name: impl rustix::path::Arg) -> Result<bool, Errno> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(errno) => Err(errno),
    }
}

fn totals(inventory: &[Entry]) -> Totals {
    let mut totals = Totals::default();
    for entry in inventory {
        if entry.directory {
            totals.directories += 1;
        } else {
            totals.files += 1;
            totals.bytes = totals.bytes.saturating_add(entry.size);
        }
    }
    totals
}

fn entry_of(path: PathBuf, metadata: &std::fs::Metadata) -> Entry {
    Entry {
        path,
        directory: metadata.is_dir(),
        mode: metadata.mode() & 0o7777,
        size: if metadata.is_dir() { 0 } else { metadata.size() },
        dev: metadata.dev(),
        ino: metadata.ino(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        ctime: (metadata.ctime(), metadata.ctime_nsec()),
    }
}

fn metadata_of(fd: &OwnedFd) -> Result<std::fs::Metadata, Errno> {
    let file = File::from(fd.try_clone().map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))?);
    file.metadata().map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))
}

/// Every object of the tree under `root` (the root itself first, as the
/// empty path), each examined without following a symbolic link, in a
/// deterministic order; `excluded` is left out. Anything but directories
/// and regular files is refused.
fn inventory_of(root: &OwnedFd, excluded: Option<&Path>) -> Result<Vec<Entry>, Failure> {
    let access = |path: &Path| {
        let path = display(path);
        move |errno| Failure::SourceAccess { path: path.clone(), errno }
    };
    let metadata = metadata_of(root).map_err(access(Path::new("")))?;
    let mut found = vec![entry_of(PathBuf::new(), &metadata)];
    walk(root, Path::new(""), excluded, 0, &mut found)?;
    Ok(found)
}

fn names(dir: &OwnedFd) -> Result<Vec<CString>, Errno> {
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn walk(dir: &OwnedFd, at: &Path, excluded: Option<&Path>, depth: usize, found: &mut Vec<Entry>) -> Result<(), Failure> {
    let access = |path: &Path| {
        let path = display(path);
        move |errno| Failure::SourceAccess { path: path.clone(), errno }
    };
    if depth >= DEPTH_LIMIT {
        return Err(Failure::SourceObject { path: display(at), what: "a directory nested deeper than a migration follows" });
    }
    for name in names(dir).map_err(access(at))? {
        let path = at.join(OsStr::from_bytes(name.to_bytes()));
        if Some(path.as_path()) == excluded {
            continue;
        }
        let stat = rustix::fs::statat(dir, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(access(&path))?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                let fd = open_directory(dir, &name).map_err(access(&path))?;
                let metadata = metadata_of(&fd).map_err(access(&path))?;
                found.push(entry_of(path.clone(), &metadata));
                walk(&fd, &path, excluded, depth + 1, found)?;
            }
            FileType::RegularFile => {
                let fd = open_file(dir, &name).map_err(access(&path))?;
                let metadata = metadata_of(&fd).map_err(access(&path))?;
                found.push(entry_of(path, &metadata));
            }
            FileType::Symlink => return Err(Failure::SourceObject { path: display(&path), what: "a symbolic link" }),
            _ => return Err(Failure::SourceObject { path: display(&path), what: "a device, FIFO or socket" }),
        }
    }
    Ok(())
}

fn open_file(dir: impl AsFd, name: &CStr) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())
}

/// The record that identifies a work directory as this migration's.
fn record_text(plan: &Plan) -> String {
    serde_json::json!({
        "format": RECORD_FORMAT,
        "version": RECORD_VERSION,
        "source": plan.source.to_string_lossy(),
        "destination": plan.destination.to_string_lossy(),
        "database": plan.database.to_string_lossy(),
    })
    .to_string()
}

/// Creates, or takes over from an earlier attempt, the work directory of a
/// migration whose destination does not exist, owned (M1) for the rest of
/// the attempt.
fn work_directory(plan: &Plan, parent: &OwnedFd, existed: bool, report: &mut Report) -> Result<(OwnedFd, InstallationOwnership), Failure> {
    let mut created = false;
    if !existed {
        match rustix::fs::mkdirat(parent, plan.work.as_c_str(), Mode::from_raw_mode(WORK_MODE)) {
            Ok(()) => created = true,
            // Created meanwhile by a concurrent attempt: its ownership decides.
            Err(Errno::EXIST) => {}
            Err(errno) => return Err(Failure::Work(errno)),
        }
    }
    let taken = take_over(plan, parent, Adoption::Record);
    if taken.is_err() && created {
        // Only an empty directory is removed: nothing of anyone else's.
        let _ = rustix::fs::unlinkat(parent, plan.work.as_c_str(), AtFlags::REMOVEDIR);
    }
    if taken.is_ok() {
        report.progress = Progress::Staged;
        report.work = Work::Retained;
    }
    taken.and_then(|taken| {
        point(Stop::AfterRecord)?;
        Ok(taken)
    })
}

/// Whether a work directory without a record may be taken over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Adoption {
    /// One holding nothing but probes receives this migration's record:
    /// only while the destination does not exist.
    Record,
    /// Never written to: with a commitment, a record that matches or none
    /// (the completion removes the record before the commitment).
    Never,
}

fn take_over(plan: &Plan, parent: &OwnedFd, adoption: Adoption) -> Result<(OwnedFd, InstallationOwnership), Failure> {
    let work_path = plan.parent.join(OsStr::from_bytes(plan.work.to_bytes()));
    let ownership = match InstallationOwnership::acquire(&work_path) {
        Ok(ownership) => ownership,
        Err(OwnershipError::Contended) => return Err(Failure::WorkContended),
        Err(_) => return Err(Failure::WorkUnidentified),
    };
    let work = open_directory(parent, &plan.work).map_err(Failure::Work)?;
    // The locked object must be the one opened here.
    let (held, opened) = (std::fs::metadata(&work_path), metadata_of(&work));
    match (held, opened) {
        (Ok(held), Ok(opened)) if held.dev() == opened.dev() && held.ino() == opened.ino() => {}
        _ => return Err(Failure::WorkUnidentified),
    }
    let expected = record_text(plan);
    match read_record(&work, RECORD) {
        Ok(Some(found)) if found == expected => {}
        Ok(Some(_)) => return Err(Failure::WorkUnidentified),
        Ok(None) if adoption == Adoption::Never => {}
        Ok(None) => {
            // Only a directory holding nothing of an earlier attempt but
            // its probes is taken over without a record.
            for name in names(&work).map_err(Failure::Work)? {
                if !PROBES.iter().any(|probe| probe.as_bytes() == name.to_bytes()) {
                    return Err(Failure::WorkUnidentified);
                }
            }
            write_record(&work, RECORD, &expected).map_err(Failure::Work)?;
            rustix::fs::fsync(parent).map_err(Failure::Work)?;
        }
        Err(errno) => return Err(Failure::Work(errno)),
    }
    Ok((work, ownership))
}

/// The regular file `name` in `dir`, at most [`RECORD_LIMIT`] bytes of text.
fn read_record(dir: &OwnedFd, name: impl rustix::path::Arg) -> Result<Option<String>, Errno> {
    let fd = match open_file(dir, &name.into_c_str()?) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(errno) => return Err(errno),
    };
    let metadata = metadata_of(&fd)?;
    if !metadata.is_file() || metadata.size() > RECORD_LIMIT {
        return Err(Errno::INVAL);
    }
    let mut text = String::new();
    File::from(fd)
        .take(RECORD_LIMIT)
        .read_to_string(&mut text)
        .map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))?;
    Ok(Some(text))
}

/// Creates `name` in `dir` holding `text`, synchronized with its directory.
fn write_record(dir: &OwnedFd, name: &str, text: &str) -> Result<(), Errno> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::from_raw_mode(0o600))?;
    let mut file = File::from(fd);
    file.write_all(text.as_bytes()).map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))?;
    rustix::fs::fsync(&file)?;
    rustix::fs::fsync(dir)
}

/// What a commitment records beyond its binding (the source, destination
/// and database location, compared on reading), each as recorded.
struct Commitment {
    standing: serde_json::Value,
    database: serde_json::Value,
    source: serde_json::Value,
    published: serde_json::Value,
}

fn standing_value(kind: Kind) -> serde_json::Value {
    match kind {
        Kind::Established { installation, store } => {
            serde_json::json!({ "kind": kind.name(), "installation": installation.hex(), "store": store.hex() })
        }
        _ => serde_json::json!({ "kind": kind.name() }),
    }
}

fn database_value(standing: DatabaseStanding) -> serde_json::Value {
    match standing {
        DatabaseStanding::Established(identity) => serde_json::json!({ "standing": "established", "identity": identity.hex().as_str() }),
        DatabaseStanding::Absent => serde_json::json!({ "standing": "absent" }),
        DatabaseStanding::Invalid => serde_json::json!({ "standing": "invalid" }),
    }
}

fn commitment_text(plan: &Plan, commitment: &Commitment) -> String {
    serde_json::json!({
        "format": COMMITMENT_FORMAT,
        "version": COMMITMENT_VERSION,
        "source": plan.source.to_string_lossy(),
        "destination": plan.destination.to_string_lossy(),
        "database": plan.database.to_string_lossy(),
        "standing": commitment.standing,
        "application_database": commitment.database,
        "source_content": commitment.source,
        "published_content": commitment.published,
    })
    .to_string()
}

/// This migration's commitment beside the destination, if there is one.
/// One that is unreadable, malformed or bound to another source,
/// destination or database location is refused, unchanged.
fn read_commitment(parent: &OwnedFd, plan: &Plan) -> Result<Option<Commitment>, Failure> {
    let text = match read_record(parent, plan.commitment.as_c_str()) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(None),
        Err(_) => return Err(Failure::CommitmentUnidentified),
    };
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| Failure::CommitmentUnidentified)?;
    let bound = value["format"] == COMMITMENT_FORMAT
        && value["version"] == COMMITMENT_VERSION
        && value["source"] == *plan.source.to_string_lossy()
        && value["destination"] == *plan.destination.to_string_lossy()
        && value["database"] == *plan.database.to_string_lossy();
    let field = |name: &str| value.get(name).filter(|field| field.is_object()).cloned();
    match (bound, field("standing"), field("application_database"), field("source_content"), field("published_content")) {
        (true, Some(standing), Some(database), Some(source), Some(published)) => Ok(Some(Commitment { standing, database, source, published })),
        _ => Err(Failure::CommitmentUnidentified),
    }
}

/// Makes the commitment durable beside the work directory: written and
/// synchronized inside it, then renamed beside it without replacement and
/// the containing directory synchronized. It is established only once that
/// synchronization succeeds.
/// `committed` is set once the commitment is in place (durable or not), so
/// that a failure withdraws this attempt's commitment and never another's.
fn commit(plan: &Plan, parent: &OwnedFd, work: &OwnedFd, commitment: &Commitment, committed: &mut bool) -> Result<(), Failure> {
    match rustix::fs::unlinkat(work, PENDING, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(errno) => return Err(Failure::Work(errno)),
    }
    write_record(work, PENDING, &commitment_text(plan, commitment)).map_err(Failure::Work)?;
    rustix::fs::renameat_with(work, PENDING, parent, plan.commitment.as_c_str(), RenameFlags::NOREPLACE).map_err(|errno| match errno {
        Errno::EXIST => Failure::CommitmentUnidentified,
        errno => Failure::Work(errno),
    })?;
    *committed = true;
    rustix::fs::fsync(parent).map_err(Failure::Work)?;
    rustix::fs::fsync(work).map_err(Failure::Work)
}

/// Removes the commitment of a staging that was never published, durably.
fn withdraw(parent: &OwnedFd, plan: &Plan) -> Result<(), Errno> {
    match rustix::fs::unlinkat(parent, plan.commitment.as_c_str(), AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(errno) => return Err(errno),
    }
    rustix::fs::fsync(parent)
}

/// Establishes the destination capabilities the installation contract relies
/// on, inside the work directory: not network storage, enough space and
/// inodes for `needed` (bytes and objects; a filesystem that reports no
/// inode count, as some allocate them dynamically, is not checked for
/// inodes), and a working no-replace rename and exchange. Leaves no probe
/// behind on success. A momentary check: other writers to the same storage
/// can still exhaust it, which the copy then reports before publication.
fn qualify(work: &OwnedFd, needed: Needed, report: &mut Report) -> Result<(), Failure> {
    let statfs = rustix::fs::fstatfs(work).map_err(Failure::Work)?;
    let magic = statfs.f_type as u64 & 0xffff_ffff;
    report.filesystem = Some(magic);
    if network(magic) {
        return Err(Failure::NetworkStorage(magic));
    }
    let statvfs = rustix::fs::fstatvfs(work).map_err(Failure::Work)?;
    let available = statvfs.f_bavail.saturating_mul(statvfs.f_frsize);
    if available < needed.bytes {
        return Err(Failure::Space { needed: needed.bytes, available });
    }
    if statvfs.f_files != 0 && statvfs.f_favail < needed.objects {
        return Err(Failure::Inodes { needed: needed.objects, available: statvfs.f_favail });
    }
    clear_probes(work).map_err(Failure::Work)?;
    let probed = probe(work);
    let cleared = clear_probes(work).map_err(Failure::Work);
    probed.and(cleared)
}

/// Whether a filesystem of statfs type `magic` is network storage, refused
/// whatever its capabilities. Every other filesystem is decided by its
/// capabilities alone: there is no list of accepted local filesystems.
fn network(magic: u64) -> bool {
    matches!(magic, SMB2_MAGIC | CIFS_MAGIC | NFS_MAGIC)
}

fn probe(work: &OwnedFd) -> Result<(), Failure> {
    let [a, b, c] = PROBES;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for (name, contents) in [(a, b"a".as_slice()), (b, b"b".as_slice())] {
        let fd = rustix::fs::openat(work, name, flags, Mode::from_raw_mode(0o600)).map_err(Failure::Work)?;
        File::from(fd).write_all(contents).map_err(|error| Failure::Work(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    }
    let primitive = "renameat2 RENAME_NOREPLACE";
    rustix::fs::renameat_with(work, a, work, c, RenameFlags::NOREPLACE)
        .map_err(|errno| Failure::Capability { primitive, errno: Some(errno) })?;
    match rustix::fs::renameat_with(work, c, work, b, RenameFlags::NOREPLACE) {
        Err(Errno::EXIST) => {}
        Err(errno) => return Err(Failure::Capability { primitive, errno: Some(errno) }),
        Ok(()) => return Err(Failure::Capability { primitive, errno: None }),
    }
    let primitive = "renameat2 RENAME_EXCHANGE";
    rustix::fs::renameat_with(work, b, work, c, RenameFlags::EXCHANGE).map_err(|errno| Failure::Capability { primitive, errno: Some(errno) })?;
    let mut exchanged = Vec::new();
    let fd = open_file(work, c"probe-c").map_err(Failure::Work)?;
    File::from(fd).read_to_end(&mut exchanged).map_err(|error| Failure::Work(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    if exchanged != b"b" {
        return Err(Failure::Capability { primitive, errno: None });
    }
    rustix::fs::fsync(work).map_err(|errno| Failure::Capability { primitive: "directory synchronization", errno: Some(errno) })
}

fn clear_probes(work: &OwnedFd) -> Result<(), Errno> {
    for name in PROBES {
        match rustix::fs::unlinkat(work, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(errno),
        }
    }
    Ok(())
}

/// Removes the tree `name` in `dir` (no symbolic link followed: a link is
/// removed as itself).
fn remove_tree(dir: &OwnedFd, name: impl rustix::path::Arg + Copy) -> Result<(), Errno> {
    let stat = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => return Err(errno),
    };
    if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        let fd = rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
        // A directory whose mode denies its owner writing cannot be emptied.
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))?;
        for child in names(&fd)? {
            remove_tree(&fd, child.as_c_str())?;
        }
        rustix::fs::fsync(&fd)?;
        drop(fd);
        rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)
    } else {
        rustix::fs::unlinkat(dir, name, AtFlags::empty())
    }
}

/// The work directory's own files other than its record and staging.
fn clear_work(work: &OwnedFd) -> Result<(), Errno> {
    clear_probes(work)?;
    match rustix::fs::unlinkat(work, PENDING, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(errno) => Err(errno),
    }
}

/// Discards what a failed attempt staged before publication, unless it was
/// an interruption, which leaves everything as a crash would. This
/// attempt's commitment (`committed`) is withdrawn first, so none outlives
/// the staging it describes.
fn discard(parent: &OwnedFd, plan: &Plan, work: &OwnedFd, committed: bool, failure: &Failure, report: &mut Report) {
    #[cfg(test)]
    if matches!(failure, Failure::Interrupted(_)) {
        report.work = Work::Retained;
        return;
    }
    let _ = failure;
    let withdrawn = if committed { withdraw(parent, plan) } else { Ok(()) };
    let staging = withdrawn.and_then(|()| remove_tree(work, STAGED));
    if staging.is_ok() && point(Stop::DuringDiscard).is_err() {
        report.work = Work::Retained;
        return;
    }
    let removed = staging
        .and_then(|()| clear_work(work))
        .and_then(|()| match rustix::fs::unlinkat(work, RECORD, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(errno) => Err(errno),
        })
        .and_then(|()| rustix::fs::unlinkat(parent, plan.work.as_c_str(), AtFlags::REMOVEDIR))
        .and_then(|()| rustix::fs::fsync(parent));
    match removed {
        Ok(()) => {
            report.work = Work::Removed;
            report.progress = Progress::Unchanged;
        }
        Err(_) => report.work = Work::Retained,
    }
}

/// The copied tree's digests, by relative path.
type Digests = Vec<(PathBuf, [u8; 32])>;

/// What the destination storage must hold for a staging.
#[derive(Clone, Copy, Debug)]
struct Needed {
    bytes: u64,
    objects: u64,
}

/// Every byte and an allocation block per object of the inventory, and what
/// the examination of the staged copy can add while it runs: consolidating
/// the database's log grows the database by at most the log's size before
/// the log is truncated, beside the log's shared-memory index (32 KiB per
/// 4,096 frames of at least 512 bytes, and its first 32 KiB), and the
/// objects of [`CREATED_OBJECTS`]. Filesystem metadata and allocation
/// granularity beyond a block per object are not established.
fn needed(inventory: &[Entry], database: &Path) -> Needed {
    let log = PathBuf::from(OsStr::from_bytes(&[database.as_os_str().as_bytes(), b"-wal"].concat()));
    let log_bytes = inventory.iter().find(|entry| entry.path == log).map_or(0, |entry| entry.size);
    let consolidation = log_bytes.saturating_add(log_bytes / 64).saturating_add(32 * 1024);
    let objects = u64::try_from(inventory.len()).unwrap_or(u64::MAX).saturating_add(CREATED_OBJECTS);
    Needed { bytes: totals(inventory).bytes.saturating_add(objects.saturating_mul(4096)).saturating_add(consolidation), objects }
}

/// Qualifies the destination, copies the source into the staged root,
/// verifies it against the source and examines it as ordinary startup
/// would. Returns the migrated database's identity standing, the
/// commitment of exactly this staged installation and its content.
fn stage(plan: &Plan, source: &Source<'_>, work: &OwnedFd, report: &mut Report) -> Result<(DatabaseStanding, Commitment, Tree), Failure> {
    let (source_root, inventory, excluded) = (source.root, source.inventory, source.excluded);
    qualify(work, needed(inventory, &plan.database), report)?;
    rustix::fs::mkdirat(work, STAGED, Mode::from_raw_mode(0o700)).map_err(|errno| Failure::Copy { path: ".".to_owned(), errno })?;
    let staged = rustix::fs::openat(work, STAGED, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
        .map_err(|errno| Failure::Copy { path: ".".to_owned(), errno })?;
    let digests = copy_all(source_root, &staged, inventory)?;
    finish_directory(&staged, &inventory[0], ".")?;
    rustix::fs::fsync(work).map_err(|errno| Failure::Copy { path: ".".to_owned(), errno })?;
    point(Stop::AfterCopy)?;

    // A consistent copy: nothing in the source changed from its inventory to
    // now, and no other process holds its database.
    let now = inventory_of(source_root, Some(excluded))?;
    if let Some(changed) = first_difference(inventory, &now) {
        return Err(Failure::SourceChanged(changed));
    }
    let source_database = plan.source.join(&plan.database);
    source.installation.refuse_foreign_database_holders(&source_database).map_err(Failure::SourceHolder)?;
    report.source_unchanged = true;

    // The staged tree is exactly the inventory, byte for byte.
    let staged_inventory = staged_inventory(&staged)?;
    verify_staged(&staged, inventory, &staged_inventory, &digests)?;

    // Examined as ordinary startup examines it.
    let staged_path = plan.parent.join(OsStr::from_bytes(plan.work.to_bytes())).join(STAGED);
    let database = examine_database(&staged_path.join(&plan.database))?;
    examine_authority(&staged_path, &rebased(&plan.destination_paths, &plan.destination, &staged_path), report.kind)?;
    point(Stop::BeforePublication)?;

    // The commitment binds the final examined state, not the source bytes:
    // consolidating the log rewrote the database and removed its log. Files
    // the examination left untouched keep the digests verified above.
    let verified = Tree::of_parts(&staged_inventory, &digests);
    let published = tree_of(&staged, None, Some(&verified)).map_err(|error| error.into_failure(Side::Staged))?;
    let commitment = Commitment {
        standing: standing_value(source.kind),
        database: database_value(database),
        source: Tree::of_parts(inventory, &digests).summary(),
        published: published.summary(),
    };
    Ok((database, commitment, published))
}

/// The content of an installation tree: every object's path, type, mode
/// (without set-id bits, which a copy does not carry) and size and every
/// file's SHA-256, in the inventory's deterministic order, with each
/// object's metadata. Modification and change times are not content: the
/// copy, its examination and the publication's rename change them.
struct Tree {
    entries: Vec<(Entry, Option<[u8; 32]>)>,
}

impl Tree {
    /// `inventory` with the digests of its files from `digests`.
    fn of_parts(inventory: &[Entry], digests: &Digests) -> Tree {
        let digests: std::collections::HashMap<&Path, &[u8; 32]> = digests.iter().map(|(path, digest)| (path.as_path(), digest)).collect();
        let entries = inventory
            .iter()
            .map(|entry| (entry.clone(), if entry.directory { None } else { digests.get(entry.path.as_path()).map(|digest| **digest) }))
            .collect();
        Tree { entries }
    }

    /// The nonsecret summary a commitment records: the object count, the
    /// file bytes and one digest of the whole content (no file's digest).
    fn summary(&self) -> serde_json::Value {
        let mut hasher = Sha256::new();
        hasher.update(b"creatorcrate-installation-content-v1\0");
        let mut bytes = 0u64;
        for (entry, digest) in &self.entries {
            let path = entry.path.as_os_str().as_bytes();
            hasher.update(u64::try_from(path.len()).unwrap_or(u64::MAX).to_le_bytes());
            hasher.update(path);
            hasher.update([u8::from(entry.directory)]);
            hasher.update((entry.mode & 0o1777).to_le_bytes());
            hasher.update(entry.size.to_le_bytes());
            hasher.update(digest.unwrap_or([0; 32]));
            bytes = bytes.saturating_add(entry.size);
        }
        let digest: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        serde_json::json!({ "objects": self.entries.len(), "bytes": bytes, "sha256": digest })
    }
}

/// Where a tree was read, for its failures' wording.
#[derive(Clone, Copy)]
enum Side {
    Source,
    Staged,
    Published,
}

/// Why a tree could not be read.
enum TreeError {
    Access { path: String, errno: Errno },
    Object { path: String, what: &'static str },
    Changed(String),
}

impl TreeError {
    fn into_failure(self, side: Side) -> Failure {
        match (side, self) {
            (Side::Source, TreeError::Access { path, errno }) => Failure::SourceAccess { path, errno },
            (Side::Source, TreeError::Object { path, what }) => Failure::SourceObject { path, what },
            (Side::Source, TreeError::Changed(path)) => Failure::SourceChanged(path),
            (Side::Staged, TreeError::Access { path, errno }) => Failure::Copy { path, errno },
            (Side::Staged, TreeError::Object { path, .. } | TreeError::Changed(path)) => Failure::Corrupted(path),
            (Side::Published, TreeError::Access { path, errno }) => Failure::Verification(format!("{path} could not be read: {errno}")),
            (Side::Published, TreeError::Object { path, what }) => Failure::Verification(format!("it holds {what} at {path}")),
            (Side::Published, TreeError::Changed(path)) => Failure::Verification(format!("{path} changed while it was read")),
        }
    }
}

/// The content of the tree under `root` (`excluded` left out). A file whose
/// metadata (identity, size, mode, modification and change time) equals its
/// entry in `known` keeps that entry's digest; every other file is read.
fn tree_of(root: &OwnedFd, excluded: Option<&Path>, known: Option<&Tree>) -> Result<Tree, TreeError> {
    let inventory = inventory_of(root, excluded).map_err(|failure| match failure {
        Failure::SourceAccess { path, errno } => TreeError::Access { path, errno },
        Failure::SourceObject { path, what } => TreeError::Object { path, what },
        other => TreeError::Changed(other.to_string()),
    })?;
    let known: std::collections::HashMap<&Path, &(Entry, Option<[u8; 32]>)> =
        known.map(|tree| tree.entries.iter().map(|known| (known.0.path.as_path(), known)).collect()).unwrap_or_default();
    let mut entries = Vec::with_capacity(inventory.len());
    for entry in inventory {
        let digest = if entry.directory {
            None
        } else {
            match known.get(entry.path.as_path()) {
                Some((same, Some(digest))) if *same == entry => Some(*digest),
                _ => Some(digest_of(root, &entry)?),
            }
        };
        entries.push((entry, digest));
    }
    Ok(Tree { entries })
}

/// The SHA-256 of the file `entry` under `root`, which must still be the
/// inventoried object, unchanged, once it is read to its end.
fn digest_of(root: &OwnedFd, entry: &Entry) -> Result<[u8; 32], TreeError> {
    let access = |errno| TreeError::Access { path: entry.display(), errno };
    let fd = rustix::fs::openat(root, entry.path.as_path(), OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())
        .map_err(access)?;
    let unchanged = |fd: &OwnedFd| -> Result<(), TreeError> {
        let metadata = metadata_of(fd).map_err(access)?;
        if entry_of(entry.path.clone(), &metadata) != *entry {
            return Err(TreeError::Changed(entry.display()));
        }
        Ok(())
    };
    unchanged(&fd)?;
    let mut file = File::from(fd.try_clone().map_err(|error| access(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(access(Errno::from_io_error(&error).unwrap_or(Errno::IO))),
        };
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    if total != entry.size {
        return Err(TreeError::Changed(entry.display()));
    }
    unchanged(&fd)?;
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hasher.finalize());
    Ok(digest)
}

/// Copies the inventory, in its pre-order, from `source_root` into `staged`:
/// each directory is created as its parent's child, and finished (mode,
/// time, synchronization) once everything in it is copied.
fn copy_all(source_root: &OwnedFd, staged: &OwnedFd, inventory: &[Entry]) -> Result<Digests, Failure> {
    let mut digests = Digests::new();
    // The directories being copied, innermost last, each with its source
    // and staged descriptors.
    let mut open: Vec<(&Entry, OwnedFd, OwnedFd)> = Vec::new();
    for entry in &inventory[1..] {
        let parent = entry.path.parent().unwrap_or(Path::new(""));
        while open.last().is_some_and(|(top, _, _)| top.path != parent) {
            let (top, _, into) = open.pop().expect("a directory is open");
            finish_directory(&into, top, &top.display())?;
        }
        let name = entry.path.file_name().expect("a child has a name");
        let name = CString::new(name.as_bytes()).map_err(|_| Failure::SourceObject { path: entry.display(), what: "an unusable name" })?;
        let copy = |errno| Failure::Copy { path: entry.display(), errno };
        let access = |errno| Failure::SourceAccess { path: entry.display(), errno };
        let opened = {
            let (from_dir, into_dir) = match open.last() {
                Some((_, from, into)) => (from, into),
                None => (source_root, staged),
            };
            if entry.directory {
                rustix::fs::mkdirat(into_dir, name.as_c_str(), Mode::from_raw_mode(0o700)).map_err(copy)?;
                let into = open_directory(into_dir, &name).map_err(copy)?;
                let from = open_directory(from_dir, &name).map_err(access)?;
                same(&from, entry)?;
                Some((from, into))
            } else {
                let digest = copy_file(from_dir, into_dir, &name, entry)?;
                digests.push((entry.path.clone(), digest));
                if digests.len() == 1 {
                    point(Stop::DuringCopy)?;
                }
                None
            }
        };
        if let Some((from, into)) = opened {
            open.push((entry, from, into));
        }
    }
    while let Some((top, _, into)) = open.pop() {
        finish_directory(&into, top, &top.display())?;
    }
    Ok(digests)
}

/// Whether the open object is still the inventoried one, unchanged.
fn same(fd: &OwnedFd, entry: &Entry) -> Result<(), Failure> {
    let metadata = metadata_of(fd).map_err(|errno| Failure::SourceAccess { path: entry.display(), errno })?;
    let now = entry_of(entry.path.clone(), &metadata);
    if &now != entry {
        return Err(Failure::SourceChanged(entry.display()));
    }
    Ok(())
}

fn copy_file(source: &OwnedFd, staged: &OwnedFd, name: &CStr, entry: &Entry) -> Result<[u8; 32], Failure> {
    let copy = |errno| Failure::Copy { path: entry.display(), errno };
    let io_copy = |error: std::io::Error| copy(Errno::from_io_error(&error).unwrap_or(Errno::IO));
    let from = open_file(source, name).map_err(|errno| Failure::SourceAccess { path: entry.display(), errno })?;
    same(&from, entry)?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let into = rustix::fs::openat(staged, name, flags, Mode::from_raw_mode(0o600)).map_err(copy)?;
    let mut reader = File::from(from.try_clone().map_err(io_copy)?);
    let mut writer = File::from(into);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(Failure::SourceAccess { path: entry.display(), errno: Errno::from_io_error(&error).unwrap_or(Errno::IO) });
            }
        };
        writer.write_all(&buffer[..read]).map_err(io_copy)?;
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    // Read to its end: the bytes copied are the whole inventoried object,
    // which did not change while it was read.
    if total != entry.size {
        return Err(Failure::SourceChanged(entry.display()));
    }
    same(&from, entry)?;
    rustix::fs::fchmod(&writer, Mode::from_raw_mode(entry.mode & 0o1777)).map_err(copy)?;
    let modified = std::time::UNIX_EPOCH + duration(entry.mtime);
    writer.set_times(std::fs::FileTimes::new().set_modified(modified)).map_err(io_copy)?;
    rustix::fs::fsync(&writer).map_err(copy)?;
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hasher.finalize());
    Ok(digest)
}

fn duration((seconds, nanoseconds): (i64, i64)) -> std::time::Duration {
    std::time::Duration::new(u64::try_from(seconds).unwrap_or(0), u32::try_from(nanoseconds).unwrap_or(0))
}

/// Gives a copied directory its source's mode and modification time, once
/// its contents are complete, and synchronizes it.
fn finish_directory(into: &OwnedFd, entry: &Entry, path: &str) -> Result<(), Failure> {
    let copy = |errno| Failure::Copy { path: path.to_owned(), errno };
    rustix::fs::fchmod(into, Mode::from_raw_mode(entry.mode & 0o1777)).map_err(copy)?;
    let file = File::from(into.try_clone().map_err(|error| copy(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?);
    let modified = std::time::UNIX_EPOCH + duration(entry.mtime);
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .map_err(|error| copy(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    rustix::fs::fsync(into).map_err(copy)
}

/// The first object in which two inventories differ (identity, type, mode,
/// size, modification or change time, or presence).
fn first_difference(before: &[Entry], after: &[Entry]) -> Option<String> {
    for (a, b) in before.iter().zip(after) {
        if a != b {
            return Some(if a.path == b.path { a.display() } else { a.display().min(b.display()) });
        }
    }
    match before.len().cmp(&after.len()) {
        std::cmp::Ordering::Less => Some(after[before.len()].display()),
        std::cmp::Ordering::Greater => Some(before[after.len()].display()),
        std::cmp::Ordering::Equal => None,
    }
}

fn staged_inventory(staged: &OwnedFd) -> Result<Vec<Entry>, Failure> {
    inventory_of(staged, None).map_err(|failure| match failure {
        Failure::SourceAccess { path, errno } => Failure::Copy { path, errno },
        Failure::SourceObject { path, .. } => Failure::Corrupted(path),
        other => other,
    })
}

/// The staged tree holds exactly the inventoried objects, each of its type,
/// mode and size, and every file exactly the bytes read from the source.
fn verify_staged(staged: &OwnedFd, inventory: &[Entry], found: &[Entry], digests: &Digests) -> Result<(), Failure> {
    if inventory.len() != found.len() {
        return Err(Failure::Corrupted(first_difference_by_path(inventory, found)));
    }
    for (expected, found) in inventory.iter().zip(found) {
        let differs = expected.path != found.path
            || expected.directory != found.directory
            || (expected.mode & 0o1777) != (found.mode & 0o1777)
            || expected.size != found.size
            || (!expected.directory && expected.mtime != found.mtime);
        if differs {
            return Err(Failure::Corrupted(expected.display()));
        }
    }
    for (path, digest) in digests {
        let fd = rustix::fs::openat(staged, path.as_path(), OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
            .map_err(|errno| Failure::Copy { path: display(path), errno })?;
        let mut file = File::from(fd);
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; CHUNK];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| Failure::Copy { path: display(path), errno: Errno::from_io_error(&error).unwrap_or(Errno::IO) })?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        if hasher.finalize().as_slice() != digest.as_slice() {
            return Err(Failure::Corrupted(display(path)));
        }
    }
    Ok(())
}

fn first_difference_by_path(expected: &[Entry], found: &[Entry]) -> String {
    let found_paths: Vec<&PathBuf> = found.iter().map(|entry| &entry.path).collect();
    let expected_paths: Vec<&PathBuf> = expected.iter().map(|entry| &entry.path).collect();
    expected
        .iter()
        .find(|entry| !found_paths.contains(&&entry.path))
        .or_else(|| found.iter().find(|entry| !expected_paths.contains(&&entry.path)))
        .map_or_else(|| ".".to_owned(), Entry::display)
}

/// Opens the staged application database as the application does (WAL),
/// checks its integrity, reads its logical identity, consolidates its log
/// into the database file and closes it checked. Never creates anything and
/// never enrolls or rewrites the identity.
fn examine_database(path: &Path) -> Result<DatabaseStanding, Failure> {
    use rusqlite::{Connection, OpenFlags};
    let failed = |error: rusqlite::Error| Failure::DestinationDatabase(sqlite_text(&error));
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(failed)?;
    let examined = (|| -> Result<DatabaseStanding, Failure> {
        conn.busy_timeout(std::time::Duration::ZERO).map_err(failed)?;
        let journal: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0)).map_err(failed)?;
        if !journal.eq_ignore_ascii_case("wal") {
            return Err(Failure::DestinationDatabase(format!("journal_mode is {journal}, expected wal")));
        }
        let mut statement = conn.prepare("PRAGMA integrity_check").map_err(failed)?;
        let results: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(failed)?
            .take(4)
            .collect::<Result<_, _>>()
            .map_err(failed)?;
        drop(statement);
        if results != ["ok"] {
            return Err(Failure::DestinationDatabase("its integrity check did not pass".to_owned()));
        }
        let standing = identity_of(&conn).map_err(failed)?;
        let (busy, _, _): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(failed)?;
        if busy != 0 {
            return Err(Failure::DestinationDatabase("its log could not be consolidated".to_owned()));
        }
        Ok(standing)
    })();
    let standing = match conn.close() {
        Ok(()) => examined?,
        Err((_, error)) => {
            return Err(examined.err().unwrap_or_else(|| Failure::DestinationDatabase(format!("its closure failed: {}", sqlite_text(&error)))));
        }
    };
    settle_log(path)?;
    Ok(standing)
}

/// After a successful truncating checkpoint and a checked close, nothing
/// of the log remains to apply: a log left beside the database must be
/// empty and is removed, with the shared-memory index, whichever SQLite
/// left, so the published database is one file.
fn settle_log(path: &Path) -> Result<(), Failure> {
    let failed = |errno: Errno| Failure::DestinationDatabase(format!("its log could not be settled: {errno}"));
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Failure::DestinationDatabase("its location has no directory".to_owned()));
    };
    let directory = open_root(directory).map_err(failed)?;
    for suffix in ["-wal", "-shm"] {
        let companion = [name.as_bytes(), suffix.as_bytes()].concat();
        let companion = CString::new(companion).map_err(|_| failed(Errno::INVAL))?;
        match rustix::fs::statat(&directory, companion.as_c_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => continue,
            Err(errno) => return Err(failed(errno)),
            Ok(stat) if suffix == "-wal" && stat.st_size != 0 => {
                return Err(Failure::DestinationDatabase("its log still holds frames after consolidation".to_owned()));
            }
            Ok(_) => {}
        }
        match rustix::fs::unlinkat(&directory, companion.as_c_str(), AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(failed(errno)),
        }
    }
    rustix::fs::fsync(&directory).map_err(failed)
}

fn sqlite_text(error: &rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(code) => format!("SQLite {code:?}"),
        None => "SQLite failure".to_owned(),
    }
}

/// The staged installation under its own ownership: the source's standing
/// and identities, and established authority admitted by ordinary opening
/// (schema, consistency and the evidence's pepper binding).
fn examine_authority(root: &Path, configured: &[ManagedPath], kind: Option<Kind>) -> Result<(), Failure> {
    let installation = Installation::establish(root, configured).map_err(Failure::DestinationAuthentication)?;
    let checked = (|| -> Result<(), Failure> {
        let standing = installation.standing().map_err(Failure::DestinationAuthentication)?;
        if Kind::of(&standing) != kind {
            return Err(Failure::DestinationStanding(format!("its standing is {}", standing_text(&standing))));
        }
        if matches!(kind, Some(Kind::Established { .. })) {
            let store = installation.open().map_err(Failure::DestinationAuthentication)?;
            store.close().map_err(Failure::DestinationAuthentication)?;
        }
        Ok(())
    })();
    match installation.release() {
        Ok(()) => checked,
        Err((_, error)) => checked.and(Err(Failure::DestinationAuthentication(error))),
    }
}

/// Publishes the staged root at the destination in one no-replace rename
/// and makes the publication durable.
fn publish(plan: &Plan, parent: &OwnedFd, work: &OwnedFd) -> Result<(), Failure> {
    rustix::fs::renameat_with(work, STAGED, parent, plan.name.as_c_str(), RenameFlags::NOREPLACE).map_err(Failure::Publication)?;
    synchronize(parent, Fault::Publication).map_err(Failure::PublicationUncertain)?;
    rustix::fs::fsync(work).map_err(Failure::PublicationUncertain)
}

/// How the published destination's content is established.
#[derive(Clone, Copy)]
enum Recognition<'a> {
    /// Just published by this attempt, from the staged installation whose
    /// content is known: files whose metadata is unchanged keep their
    /// digests, and the source, under continuous ownership, was verified
    /// unchanged after the copy.
    Published(&'a Tree),
    /// Published by an earlier attempt: every byte of the destination and
    /// of the source is read again.
    Resumed,
}

/// Verifies the published installation as the committed publication under
/// its own ownership, held until its cleanup ends, and completes the
/// migration: the publication made durable, the work directory removed and
/// the commitment removed last. Nothing that does not verify is changed.
fn complete(
    plan: &Plan,
    parent: &OwnedFd,
    work: Option<&OwnedFd>,
    commitment: &Commitment,
    source: &Source<'_>,
    recognition: Recognition<'_>,
    report: &mut Report,
) -> Result<(), Failure> {
    let installation = Installation::establish(&plan.destination, &plan.destination_paths).map_err(Failure::DestinationOwnership)?;
    let completed = verify_published(plan, &installation, commitment, source, recognition, report)
        .and_then(|database| {
            report.database = Some(database);
            settle_publication(plan, parent, work, report)
        });
    report.destination = settle(installation, Party::Destination);
    match (completed, &report.destination) {
        (Ok(()), Custody::Retained(error)) => Err(Failure::DestinationCustody(error.to_string())),
        (completed, _) => completed,
    }
}

/// Establishes, in order, that the published destination is exactly the
/// committed publication before anything opens it through SQLite, then
/// examines it as the staged copy was examined, and that the examination
/// left it exactly as committed. Returns its logical database identity.
fn verify_published(
    plan: &Plan,
    installation: &Installation,
    commitment: &Commitment,
    source: &Source<'_>,
    recognition: Recognition<'_>,
    report: &mut Report,
) -> Result<DatabaseStanding, Failure> {
    let unverified = |detail: &str| Failure::Verification(detail.to_owned());
    installation.inspect_only(true);
    let standing = installation.standing().map_err(|error| Failure::Verification(error.to_string()))?;
    if Kind::of(&standing).map(standing_value).as_ref() != Some(&commitment.standing) {
        return Err(Failure::Verification(format!("its standing is {}, not the committed one", standing_text(&standing))));
    }
    // Consolidated and closed before the commitment, the database has no
    // companion: one there now is another use of it, which a reading
    // without its log or journal would misrepresent. It is not opened.
    let database = plan.destination.join(&plan.database);
    let (Some(directory), Some(name)) = (database.parent(), database.file_name()) else {
        return Err(unverified("its application database location has no directory"));
    };
    for (suffix, what) in [("-wal", "a write-ahead log"), ("-shm", "a WAL shared-memory index"), ("-journal", "a rollback journal")] {
        let companion = directory.join(OsStr::from_bytes(&[name.as_bytes(), suffix.as_bytes()].concat()));
        match std::fs::symlink_metadata(&companion) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let errno = Errno::from_io_error(&error).unwrap_or(Errno::IO);
                return Err(Failure::Verification(format!("whether {what} lies beside its application database could not be examined: {errno}")));
            }
            Ok(_) => {
                return Err(Failure::Verification(format!(
                    "{what} lies beside its application database, which was consolidated and closed before publication"
                )));
            }
        }
    }
    installation
        .refuse_foreign_database_holders(&database)
        .map_err(|error| Failure::Verification(format!("its application database is not exclusively available: {error}")))?;
    let root = open_root(&plan.destination).map_err(|errno| Failure::Verification(format!("it could not be opened: {errno}")))?;
    let known = match recognition {
        Recognition::Published(tree) => Some(tree),
        Recognition::Resumed => None,
    };
    let content = tree_of(&root, None, known).map_err(|error| error.into_failure(Side::Published))?;
    if content.summary() != commitment.published {
        return Err(unverified(
            "its content is not the committed content: it changed after its publication, or it is not this migration's publication",
        ));
    }
    if matches!(recognition, Recognition::Resumed) {
        // The source must still be the content copied: a changed source is
        // never treated as the migration's input.
        let current = tree_of(source.root, Some(source.excluded), None).map_err(|error| error.into_failure(Side::Source))?;
        if standing_value(source.kind) != commitment.standing || current.summary() != commitment.source {
            return Err(Failure::SourceDiverged);
        }
        report.source_unchanged = true;
    }
    // Exactly the committed publication, owned: only now is it opened.
    let identity = examine_database(&database).map_err(|failure| match failure {
        Failure::DestinationDatabase(detail) => Failure::Verification(format!("its application database is not usable: {detail}")),
        other => Failure::Verification(other.to_string()),
    })?;
    if database_value(identity) != commitment.database {
        return Err(unverified("its application database's logical identity is not the committed one"));
    }
    if matches!(Kind::of(&standing), Some(Kind::Established { .. })) {
        installation.inspect_only(false);
        let store = installation.open().map_err(|error| Failure::Verification(format!("its authority is not admitted: {error}")))?;
        store.close().map_err(|error| Failure::Verification(format!("its authority's closure failed: {error}")))?;
    }
    let examined = tree_of(&root, None, Some(&content)).map_err(|error| error.into_failure(Side::Published))?;
    if examined.summary() != commitment.published {
        return Err(unverified("its examination did not leave it as committed"));
    }
    Ok(identity)
}

/// The completion's cleanup, under the destination's ownership: the
/// publication's rename is made durable before any evidence is removed, the
/// work directory is removed, and the commitment is removed last, so an
/// interruption leaves a commitment beside the verified destination, which
/// the same command verifies and completes again.
fn settle_publication(plan: &Plan, parent: &OwnedFd, work: Option<&OwnedFd>, report: &mut Report) -> Result<(), Failure> {
    rustix::fs::fsync(parent).map_err(Failure::PublicationUncertain)?;
    if let Some(work) = work {
        clear_work(work).map_err(Failure::Cleanup)?;
        match rustix::fs::unlinkat(work, RECORD, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(Failure::Cleanup(errno)),
        }
        rustix::fs::unlinkat(parent, plan.work.as_c_str(), AtFlags::REMOVEDIR).map_err(Failure::Cleanup)?;
        rustix::fs::fsync(parent).map_err(Failure::Cleanup)?;
        report.work = Work::Removed;
    }
    point(Stop::DuringCleanup)?;
    rustix::fs::unlinkat(parent, plan.commitment.as_c_str(), AtFlags::empty()).map_err(Failure::Cleanup)?;
    synchronize(parent, Fault::Completion).map_err(Failure::Cleanup)?;
    report.progress = Progress::Completed;
    Ok(())
}

/// The logical identity `conn` reads: absent where the database has no
/// `app_meta` (an outgoing installation that predates it).
fn identity_of(conn: &rusqlite::Connection) -> rusqlite::Result<DatabaseStanding> {
    let has_meta: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'app_meta')", [], |row| row.get(0))?;
    if !has_meta {
        return Ok(DatabaseStanding::Absent);
    }
    Ok(match database_identity::read(conn)? {
        Ok(database_identity::Standing::Established(identity)) => DatabaseStanding::Established(identity),
        Ok(database_identity::Standing::Absent) => DatabaseStanding::Absent,
        Err(database_identity::Invalid) => DatabaseStanding::Invalid,
    })
}

#[cfg(test)]
mod tests;
