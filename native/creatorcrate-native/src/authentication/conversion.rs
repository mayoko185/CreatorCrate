//! Exclusive, recoverable, one-time conversion of the outgoing
//! implementation's authentication authority (NAA-WP4-D01 to D06, R1 to R5).
//!
//! [`Installation::convert`] runs under the installation's continuous
//! ownership (the enclosing [`Installation`] owner holds it from before the
//! first examination to after the last verification, and every step borrows
//! it). Conversion is never authorized by what exists or is missing: a fresh
//! attempt and every repetition before retirement need a [`LegacyHandoff`],
//! the affirmation that the outgoing service and its surviving processes
//! have ended and cannot restart, which only the operator's offline
//! conversion command constructs. Each attempt also probes the application
//! database for foreign lock holders ([`probe`]), at the start, before
//! retirement is prepared and immediately before it, and re-verifies its
//! sources.
//!
//! Persistent boundaries:
//!
//! - **Before B1** nothing durable changes: the handoff, a probe, the legacy
//!   files sized ([`legacy::Sized`]) and the conversion reservation made
//!   from those sizes before anything is materialized (in the exclusive
//!   conversion after a bounded pre-examination, [`scan`]), then the files
//!   examined in full, the converted authority's allocation checked against the
//!   deployment's ([`suitability`]), the session source opened, and the
//!   retirement placement and primitives qualified on the root's own mount
//!   with qualification objects that are removed again
//!   ([`retirement::qualify`]). Any refusal leaves every durable authority
//!   as it was.
//! - **B1** publishes `Preparing(Conversion)` evidence with fresh identities:
//!   its store identity names the attempt everywhere after.
//! - **B2** creates the authentication store and, in one transaction,
//!   establishes the schema and the authority and imports every eligible
//!   session streamed from the source, then commits, closes, reopens and
//!   validates the whole prepared authority against its digest.
//! - **Before B3** the sources are re-verified (the probe; both legacy files
//!   by object, metadata and bytes; the session acquisition by its digest),
//!   the prepared authority confirmed again, and the attempt's manifest and
//!   directory sentinel prepared durably.
//! - **B3** exchanges `auth-enablement.json` with the sentinel atomically and
//!   moves the credential file into the attempt without replacing anything
//!   ([`retirement`]). From the exchange on, the outgoing implementation
//!   refuses the installation and recovery only rolls forward.
//! - **B4** confirms the sentinel, the retired files against the manifest and
//!   the prepared authority against its digest, publishes Active evidence and
//!   confirms agreement on reopening. Afterwards the installation is
//!   established and conversion is refused for good, whatever legacy material
//!   reappears.
//!
//! Recovery is deterministic from durable state. Without preparing evidence
//! nothing happened. With it and no exchange, a new handoff, the sources,
//! the reservation and qualification come first as for a fresh attempt;
//! only then is the attempt's own preparation (positively identified store
//! and attempt objects only) examined, removed and prepared again from the
//! live sources. After the
//! exchange, the exact prepared authority must be found and confirmed: a
//! missing, damaged, foreign or inconsistent one fails closed, and nothing is
//! reconstructed from retired files or application records.
//!
//! **Resources (NAA-WP4-D06, R5).** One reservation of
//! [`reservation_bytes`] in the CredentialComputations dimension, idle before
//! the authority exists, held for the whole attempt and made before any
//! legacy representation is materialized. In the operator's exclusive
//! conversion a smaller reservation of the same formula ([`scan_bytes`])
//! first holds the bounded pre-examination ([`scan`], A-D02), which reads the
//! files through one fixed buffer only. The SQLite allowances in both are the
//! provisional measured connection allowance; nothing here is a universal
//! ceiling.
//!
//! **Invocation (NAA-R11-02-DEP-04 Option A).** Production converts only
//! through the operator's offline conversion command ([`super::handoff`]),
//! whose explicit confirmation is the only production [`LegacyHandoff`], and
//! only through [`Installation::convert_exclusively`]: the ledger is then the
//! converted authority's own approved allocation, established by the
//! accounted legacy examination ([`Installation::examine_exclusively`],
//! NAA-R11-02-DEP-02, MS-DEP04-R3, A-D02). Ordinary startup never converts;
//! it only rolls a conversion interrupted after its exchange forward
//! ([`Installation::recover_conversion`]).

mod legacy;
mod probe;
pub(super) mod retirement;
mod scan;
mod sessions;
mod timestamp;

#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use rustix::fs::AtFlags;
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

pub(crate) use probe::Custody as ProbeCustody;
pub(crate) use sessions::Counts;

use super::allocation::{Allocation, CONNECTION_BYTES, InstallationFacts};
use super::evidence::{self, Evidence, Identity, Origin, PublicationError};
use super::layout::{self, DATABASE, DIRECTORY, JOURNAL};
use super::service::{Credential, ServiceError};
use super::store::{self, Authority, Outcome, Shape, Sizes};
use super::{AuthError, Fence, Installation, Object, Standing};
use crate::jobs::envelope::Envelope;
use crate::jobs::resources::{Capacities, Class, Ledger, Need, Reservation, Resource};
use legacy::{CREDENTIAL, ENABLEMENT, LegacyAuthority};
use retirement::{Manifest, Phase};

/// Affirmative authority for the legacy handoff: the outgoing service and
/// every relevant surviving outgoing process have terminated, the outgoing
/// service cannot restart for the attempt, and the installation is
/// exclusively available to it. Only the operator's offline conversion
/// command ([`super::handoff`], NAA-R11-02-DEP-04 Option A, MS-DEP04-R1)
/// constructs it in production, from the operator's explicit confirmation of
/// those three conditions: an approved operational precondition, not
/// evidence the native process verifies. It also affirms that, for the
/// attempt, no other
/// component of this process opens the application database or its WAL
/// shared memory (conversion runs before the persistence that uses them is
/// composed), so that the probe's descriptors can be released without
/// releasing a lock of this process ([`probe`]). That exclusion is
/// mandatory: the probe's descriptor-table checks verify it only
/// supplementarily and cannot synchronize with an opening between check and
/// close. The composition must also keep the installation owner, whose
/// custody may hold an exceptional probe descriptor, until the persistence
/// that opens the application database has ended, and release it only
/// through the enclosing lifecycle, whose checked closure settlement closes
/// that descriptor or keeps the installation owned. It is neither an
/// option nor a flag, and ordinary startup never constructs it.
pub(crate) struct LegacyHandoff {
    _established: (),
}

impl LegacyHandoff {
    /// The handoff the operator's confirmation establishes, held for one
    /// offline conversion command.
    pub(super) fn affirmed(_confirmation: &super::handoff::Affirmation) -> LegacyHandoff {
        LegacyHandoff { _established: () }
    }

    /// A test fixture's assertion of the handoff, standing for what the
    /// fixture itself arranged (no outgoing process, or only the ones the
    /// test controls). It is not a production handoff.
    #[cfg(test)]
    pub(crate) fn fixture_assertion() -> LegacyHandoff {
        LegacyHandoff { _established: () }
    }
}

/// Where the outgoing implementation keeps what conversion reads besides
/// its authentication files.
pub(crate) struct Sources<'a> {
    /// The application database (`DATABASE_PATH`), absolute.
    pub(crate) application_database: &'a Path,
}

/// What a foreign lock or a failed probe concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    Database,
    SharedMemory,
}

/// A legacy authentication file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyFile {
    Enablement,
    Credential,
}

/// What changed since it was examined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceObject {
    Enablement,
    Credential,
    Sessions,
}

impl From<LegacyFile> for SourceObject {
    fn from(file: LegacyFile) -> SourceObject {
        match file {
            LegacyFile::Enablement => SourceObject::Enablement,
            LegacyFile::Credential => SourceObject::Credential,
        }
    }
}

/// Why the outgoing authority is not converted as it is. Each leaves it
/// unchanged and operational for the outgoing arrangement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceDefect {
    /// Not a safe regular file (or the enablement record is missing).
    Unsafe(LegacyFile),
    Access(LegacyFile, Errno),
    /// Not exactly the record the outgoing implementation accepts.
    Malformed(LegacyFile),
    /// Enabled without a credential file.
    MissingCredential,
    /// Enabled with a credential that cannot verify anything here.
    UnsupportedCredential,
    /// Different from what was examined or prepared.
    Changed(SourceObject),
    /// The application database lacks the outgoing session representation.
    SessionTable,
    /// The application database failed (SQLite's extended code).
    Database(i32),
}

/// The attempt's objects whose identification a recovery needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Artifact {
    Namespace,
    Attempt,
    Manifest,
    Sentinel,
    Qualification,
    Store,
}

/// A retirement primitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Primitive {
    /// The retirement location is on another filesystem than the root.
    Placement,
    Exchange,
    NoReplace,
}

/// A step whose outcome a failure left unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Intent,
    Preparation,
    Exchange,
    Credential,
    Activation,
}

/// Why the prepared authority is not the one the attempt prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreparedDefect {
    Missing,
    Damaged,
    Foreign,
    Inconsistent,
}

/// Why retirement is not as it must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetirementDefect {
    Access(Artifact, Errno),
    Questionable(Artifact),
    ManifestMissing,
    ManifestMismatch,
    SentinelMissing,
    /// The credential's retirement name is taken.
    Collision,
    Missing(LegacyFile),
    /// The attempt holds something retirement never puts there.
    Unexpected,
}

/// Why a conversion did not complete. Before retirement every refusal
/// leaves the outgoing authority as it was; after it, the installation
/// stays non-operational until recovery completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConversionError {
    Storage(AuthError),
    /// The installation is not one conversion applies to.
    Refused(Standing),
    /// Native authentication is established: automatic conversion is
    /// refused permanently, whatever legacy material exists.
    Established { installation: Identity, store: Identity },
    /// Preparation needs the handoff authority.
    HandoffRequired,
    /// Another process holds a lock of the application database.
    ForeignHolder { object: Held, pid: i32 },
    Unprobeable { object: Held, errno: Errno },
    /// The probe's descriptor of `object` could not be closed safely
    /// (`errno`: why its identity or the safety of closing it could not be
    /// established) and is now in the installation owner's custody; the
    /// process's probe fence is established. Not retryable in this process.
    ProbeWithheld { object: Held, errno: Errno },
    /// An earlier probe's descriptor is, or was, in custody: no probe runs
    /// in this process again. Not retryable in this process.
    ProbeFenced,
    Source(SourceDefect),
    /// The installation cannot be accommodated by the deployment's
    /// allocation: `required` bytes of `resource` against `available`
    /// (`u64::MAX`: beyond counting).
    Unsupported { resource: Resource, required: u64, available: u64 },
    /// Capacity the conversion needs is in use.
    InUse(Resource),
    /// A retirement primitive refused: stopped before anything irreversible,
    /// or, after the exchange, a step that did not happen.
    Primitive { primitive: Primitive, errno: Errno },
    /// An object of the attempt is not positively identified: left as is.
    Unidentified(Artifact),
    PreparedAuthority(PreparedDefect),
    Retirement(RetirementDefect),
    /// A step's outcome is unknown; recovery classifies it.
    Uncertain(Step),
    #[cfg(test)]
    Interrupted(stop::Stop),
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConversionError::Storage(error) => write!(f, "authentication storage: {error}"),
            ConversionError::Refused(standing) => write!(f, "not convertible: {}", super::standing_name(standing)),
            ConversionError::Established { .. } => f.write_str("native authentication is established; legacy conversion is refused"),
            ConversionError::HandoffRequired => f.write_str("the legacy handoff authority is required"),
            ConversionError::ForeignHolder { object, pid } => write!(f, "another process ({pid}) holds the application {object:?}"),
            ConversionError::Unprobeable { object, errno } => write!(f, "application {object:?} locks not inspectable: {errno}"),
            ConversionError::ProbeWithheld { object, errno } => {
                write!(f, "application {object:?} probe descriptor withheld in custody ({errno}); probing is fenced for this process")
            }
            ConversionError::ProbeFenced => f.write_str("probing is fenced for this process by a withheld probe descriptor"),
            ConversionError::Source(defect) => write!(f, "legacy source refused: {defect:?}"),
            ConversionError::Unsupported { resource, required: u64::MAX, .. } => {
                write!(f, "conversion needs more {} than can be counted", resource.name())
            }
            ConversionError::Unsupported { resource, required, available } => {
                write!(f, "conversion needs {required} bytes of {} where {available} are allocated", resource.name())
            }
            ConversionError::InUse(resource) => write!(f, "the {} capacity is in use", resource.name()),
            ConversionError::Primitive { primitive, errno } => write!(f, "retirement primitive {primitive:?} refused: {errno}"),
            ConversionError::Unidentified(artifact) => write!(f, "{artifact:?} not positively identified; left as it is"),
            ConversionError::PreparedAuthority(defect) => write!(f, "prepared authority {defect:?}"),
            ConversionError::Retirement(defect) => write!(f, "retirement {defect:?}"),
            ConversionError::Uncertain(step) => write!(f, "outcome of {step:?} unknown"),
            #[cfg(test)]
            ConversionError::Interrupted(stop) => write!(f, "interrupted at {stop:?}"),
        }
    }
}

impl std::error::Error for ConversionError {}

/// The fixed term of the conversion reservation: statement, row and path
/// buffers, digest and comparison state, manifest and settlement working
/// state, and retirement participation.
pub(crate) const FIXED_BYTES: u64 = 65_536;
/// What the authority's fixed-size text holds: two identities, the
/// activation, the session secret and the pepper.
const AUTHORITY_FIXED_OCTETS: u64 = 32 + 32 + "eligible".len() as u64 + 64 + 64;

/// The approved conversion reservation `2·C_sql + 4·(E + K) + 5·A + 65,536`
/// for legacy files of `enablement` (E) and `credential` (K) bytes and a
/// materialized authority of `authority` (A) bytes; `None` beyond counting.
pub(crate) fn reservation_bytes(enablement: u64, credential: u64, authority: u64) -> Option<u64> {
    let connections = CONNECTION_BYTES.checked_mul(2)?;
    let inputs = enablement.checked_add(credential)?.checked_mul(4)?;
    connections.checked_add(inputs)?.checked_add(authority.checked_mul(5)?)?.checked_add(FIXED_BYTES)
}

/// The bounded pre-examination's reservation ([`scan`]): the approved
/// formula over what its one buffer holds of each file at once (at most
/// [`scan::CHUNK`] bytes of E and of K), with A bounded from that as from K.
/// It never exceeds [`reservation_bytes`] of the same files and always fits
/// the allocation of an authority they bound; `None` beyond counting.
pub(crate) fn scan_bytes(enablement: u64, credential: u64) -> Option<u64> {
    let chunk = scan::CHUNK as u64;
    let credential = credential.min(chunk);
    reservation_bytes(enablement.min(chunk), credential, authority_bound(credential)?)
}

/// A bound of A from K alone, before anything is read: the authority's
/// variable text (the operator's name and the encoded credential) lies
/// within the credential file.
fn authority_bound(credential: u64) -> Option<u64> {
    AUTHORITY_FIXED_OCTETS.checked_add(credential)
}

/// A of the examined authority, as stored in UTF-8.
fn authority_octets(authority: &LegacyAuthority) -> u64 {
    let variable = authority.operator.as_ref().map_or(0, |(username, hash)| username.len() + hash.len())
        + authority.session_secret.as_ref().map_or(0, |secret| secret.len())
        + authority.csrf_pepper.len();
    32 + 32 + "eligible".len() as u64 + variable as u64
}

/// What the attempt sized and reserved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sizing {
    /// E and K.
    pub(crate) enablement: u64,
    pub(crate) credential: u64,
    /// The A the reservation counts (bounded from K before reading).
    pub(crate) authority_bound: u64,
    pub(crate) reserved: u64,
}

/// A completed conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Converted {
    pub(crate) installation: Identity,
    pub(crate) store: Identity,
    pub(crate) enabled: bool,
    /// The sessions examined and their dispositions (only the totals when
    /// recovered after retirement).
    pub(crate) sessions: Counts,
    pub(crate) sizing: Sizing,
}

/// What an exclusive offline conversion did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// The outgoing authority was converted.
    Converted,
    /// A conversion interrupted before its exchange was repeated as the same
    /// attempt from the live sources.
    Repeated,
    /// A conversion interrupted after its exchange was rolled forward.
    RolledForward,
}

/// The allocations of the accounted legacy examination (MS-DEP02-R1, R2,
/// A-D02): conversion allocations, distinct from the operational ledger's
/// capacities and from the deployment's complete memory requirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Accounting {
    /// The approved allocation of an authority bounded by the sized files
    /// with no installed computation, in which [`Accounting::scan`] held the
    /// bounded pre-examination.
    pub(crate) sizing: Allocation,
    /// The pre-examination's reservation ([`scan_bytes`]).
    pub(crate) scan: u64,
    /// The installed computation term the pre-examination established and
    /// the full examination confirmed; `None` where the pre-examination
    /// established nothing and the full examination was held without it.
    pub(crate) installed: Option<u64>,
    /// The allocation in which the conversion's reservation held the full
    /// examination: [`Accounting::sizing`] with the installed term.
    pub(crate) examination: Allocation,
    /// The converted authority's own approved allocation: the conversion's
    /// ledger.
    pub(crate) conversion: Allocation,
}

/// A completed exclusive offline conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Exclusive {
    pub(crate) converted: Converted,
    pub(crate) disposition: Disposition,
    /// The examination's accounting; `None` for a roll-forward, which holds
    /// exactly the reservation its manifest sizes.
    pub(crate) accounting: Option<Accounting>,
}

/// The examined legacy authority and the reservation that holds it.
struct Examination {
    examined: legacy::Examined,
    sizing: Sizing,
    reservation: Reservation,
}

/// Test-only interruption points, one per consequential boundary, armed
/// per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stop {
        /// Inside the qualification, after its exchange.
        DuringQualification,
        AfterQualification,
        AfterIntent,
        DuringPreparation,
        DuringImport,
        AfterCommit,
        AfterValidation,
        BeforeRetirement,
        AfterExchange,
        AfterCredential,
        AfterActivation,
    }

    thread_local! {
        static ARMED: Cell<Option<Stop>> = const { Cell::new(None) };
        static REVERIFYING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static HOLDING: std::cell::RefCell<Option<(Stop, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
        static REFUSING: Cell<Option<(super::Primitive, rustix::io::Errno)>> = const { Cell::new(None) };
        static EXAMINING: std::cell::RefCell<Option<(&'static str, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
        static STATX: Cell<Option<Statx>> = const { Cell::new(None) };
        static FDINFO: std::cell::RefCell<Option<Result<Vec<u8>, rustix::io::Errno>>> = const { std::cell::RefCell::new(None) };
        static OBSERVED: std::cell::RefCell<Option<Vec<Observed>>> = const { std::cell::RefCell::new(None) };
        static AT_STEP: std::cell::RefCell<Option<(&'static str, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
        static REFUSED_STEP: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// One step of the accounted examination as observed: for each ledger
    /// live at it, its CredentialComputations capacity and the bytes then
    /// held there, and the ledger itself for inspection afterwards.
    pub(crate) struct Observed {
        pub(crate) step: &'static str,
        pub(crate) held: Vec<(u64, u64)>,
        pub(crate) ledgers: Vec<std::sync::Arc<crate::jobs::resources::Ledger>>,
    }

    /// Records this thread's accounted examination steps until
    /// [`observed`].
    pub(crate) fn observe_examination() {
        OBSERVED.with(|observed| *observed.borrow_mut() = Some(Vec::new()));
    }

    pub(crate) fn observed() -> Vec<Observed> {
        OBSERVED.with(|observed| observed.borrow_mut().take().unwrap_or_default())
    }

    /// Runs `run` once, when the accounted examination reaches `step`.
    pub(crate) fn at_step(step: &'static str, run: impl FnOnce() + 'static) {
        AT_STEP.with(|hook| *hook.borrow_mut() = Some((step, Box::new(run))));
    }

    /// Refuses the accounted examination's next reservation for `step` as
    /// capacity in use.
    pub(crate) fn refuse_reservation(step: &'static str) {
        REFUSED_STEP.with(|refused| refused.set(Some(step)));
    }

    pub(super) fn reservation_refused(step: &'static str) -> bool {
        let refused = REFUSED_STEP.with(Cell::get) == Some(step);
        if refused {
            REFUSED_STEP.with(|refused| refused.set(None));
        }
        refused
    }

    pub(super) fn step(step: &'static str, ledgers: &[&std::sync::Arc<crate::jobs::resources::Ledger>]) {
        use crate::jobs::resources::Resource;
        OBSERVED.with(|observed| {
            if let Some(observed) = observed.borrow_mut().as_mut() {
                observed.push(Observed {
                    step,
                    held: ledgers
                        .iter()
                        .map(|ledger| {
                            let resource = Resource::CredentialComputations;
                            (ledger.capacities().get(resource).total.bytes, ledger.in_use(resource).bytes)
                        })
                        .collect(),
                    ledgers: ledgers.iter().map(|ledger| std::sync::Arc::clone(ledger)).collect(),
                });
            }
        });
        let run = AT_STEP.with(|hook| {
            let mut hook = hook.borrow_mut();
            if hook.as_ref().is_some_and(|(at, _)| *at == step) { hook.take() } else { None }
        });
        if let Some((_, run)) = run {
            run();
        }
    }

    /// A substituted `statx` capability (controlled substitution, not a
    /// kernel without it).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Statx {
        /// The call fails with this errno, as without `statx` (`ENOSYS`) or
        /// under a system-call policy that denies it (`EPERM`).
        Unavailable(rustix::io::Errno),
        /// The call succeeds without reporting `STATX_MNT_ID`.
        WithoutMountId,
    }

    /// Substitutes this thread's `statx` capability for mount identification
    /// until changed (`None`: the actual one).
    pub(crate) fn substitute_statx(statx: Option<Statx>) {
        STATX.with(|hook| hook.set(statx));
    }

    pub(super) fn statx() -> Option<Statx> {
        STATX.with(Cell::get)
    }

    /// Substitutes what this thread reads of any descriptor's fdinfo until
    /// changed (`None`: the actual record).
    pub(crate) fn substitute_fdinfo(fdinfo: Option<Result<Vec<u8>, rustix::io::Errno>>) {
        FDINFO.with(|hook| *hook.borrow_mut() = fdinfo);
    }

    pub(super) fn fdinfo() -> Option<Result<Vec<u8>, rustix::io::Errno>> {
        FDINFO.with(|hook| hook.borrow().clone())
    }

    /// Runs `change` once, when a retirement file named `name` has been
    /// examined and is about to be opened.
    pub(crate) fn before_opening_examined(name: &'static str, change: impl FnOnce() + 'static) {
        EXAMINING.with(|hook| *hook.borrow_mut() = Some((name, Box::new(change))));
    }

    pub(super) fn opening_examined(name: &str) {
        let change = EXAMINING.with(|hook| {
            let mut hook = hook.borrow_mut();
            if hook.as_ref().is_some_and(|(at, _)| *at == name) { hook.take() } else { None }
        });
        if let Some((_, change)) = change {
            change();
        }
    }

    pub(crate) fn arm(stop: Stop) {
        ARMED.with(|armed| armed.set(Some(stop)));
    }

    /// Runs `hold` when the conversion reaches `stop`, in place of an
    /// interruption: a child process that the test then kills abruptly
    /// blocks there.
    pub(crate) fn hold(stop: Stop, hold: impl FnOnce() + 'static) {
        HOLDING.with(|holding| *holding.borrow_mut() = Some((stop, Box::new(hold))));
    }

    /// Makes the next qualifying rename of `primitive` fail with `errno`, as
    /// a filesystem without it refuses.
    pub(crate) fn refuse(primitive: super::Primitive, errno: rustix::io::Errno) {
        REFUSING.with(|refusing| refusing.set(Some((primitive, errno))));
    }

    pub(super) fn refusal(primitive: super::Primitive) -> Option<rustix::io::Errno> {
        match REFUSING.with(Cell::get) {
            Some((refused, errno)) if refused == primitive => {
                REFUSING.with(|refusing| refusing.set(None));
                Some(errno)
            }
            _ => None,
        }
    }

    /// Runs `change` once, after preparation and before the sources are
    /// re-verified, as a concurrent change of a source would.
    pub(crate) fn before_reverification(change: impl FnOnce() + 'static) {
        REVERIFYING.with(|hook| *hook.borrow_mut() = Some(Box::new(change)));
    }

    pub(super) fn reverification() {
        if let Some(change) = REVERIFYING.with(|hook| hook.borrow_mut().take()) {
            change();
        }
    }

    pub(super) fn point(stop: Stop) -> Result<(), super::ConversionError> {
        let held = HOLDING.with(|holding| {
            let mut holding = holding.borrow_mut();
            if holding.as_ref().is_some_and(|(at, _)| *at == stop) { holding.take() } else { None }
        });
        if let Some((_, hold)) = held {
            hold();
        }
        if ARMED.with(|armed| armed.get()) == Some(stop) {
            ARMED.with(|armed| armed.set(None));
            return Err(super::ConversionError::Interrupted(stop));
        }
        Ok(())
    }
}

#[cfg(test)]
use stop::Stop;

/// The prepared authority's digest: the authority and every session row as
/// stored, in identifier order, each value length-prefixed.
struct PreparedDigest(Sha256);

impl PreparedDigest {
    fn field(&mut self, value: Option<&str>) {
        match value {
            None => self.0.update([0u8]),
            Some(text) => {
                self.0.update([1u8]);
                self.0.update((text.len() as u64).to_le_bytes());
                self.0.update(text.as_bytes());
            }
        }
    }

    fn new(authority: &Authority) -> PreparedDigest {
        let mut digest = PreparedDigest(Sha256::new());
        digest.field(Some(&authority.installation.hex()));
        digest.field(Some(&authority.store.hex()));
        digest.0.update([u8::from(authority.enabled)]);
        digest.field(authority.operator_username.as_deref());
        digest.field(authority.password_hash.as_deref());
        digest.field(authority.session_secret.as_deref());
        digest.field(Some(&authority.csrf_pepper));
        digest.0.update(authority.generation.to_le_bytes());
        digest
    }

    fn session(&mut self, id: &str, operator: &str, csrf: &str, created: &str, expires: &str, generation: i64) {
        for value in [id, operator, csrf, created, expires] {
            self.field(Some(value));
        }
        self.0.update(generation.to_le_bytes());
    }

    fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

/// The digest of the authority `found` and the sessions of `conn`, read one
/// row at a time.
fn digest_of(conn: &Connection, found: &Authority) -> Result<[u8; 32], AuthError> {
    let failed = |e| store::sqlite(Object::Database, e);
    let mut digest = PreparedDigest::new(found);
    let mut statement = conn
        .prepare("SELECT id, operator_username, csrf_secret, created_at, expires_at, generation FROM sessions ORDER BY id")
        .map_err(failed)?;
    let mut rows = statement.query([]).map_err(failed)?;
    while let Some(row) = rows.next().map_err(failed)? {
        let id: String = row.get(0).map_err(failed)?;
        let operator: String = row.get(1).map_err(failed)?;
        let csrf = zeroize::Zeroizing::new(row.get::<_, String>(2).map_err(failed)?);
        let created: String = row.get(3).map_err(failed)?;
        let expires: String = row.get(4).map_err(failed)?;
        let generation: i64 = row.get(5).map_err(failed)?;
        digest.session(&id, &operator, &csrf, &created, &expires, generation);
    }
    Ok(digest.finish())
}

/// Reserves the conversion's bytes in the idle CredentialComputations
/// dimension.
fn reserve(ledger: &Arc<Ledger>, bytes: u64) -> Result<Reservation, ConversionError> {
    let resource = Resource::CredentialComputations;
    let available = ledger.capacities().get(resource).total.bytes;
    ledger.reserve(Class::Ordinary, &[(resource, Need::new(1, bytes))]).map_err(|exhausted| {
        if exhausted.never {
            ConversionError::Unsupported { resource, required: bytes, available }
        } else {
            ConversionError::InUse(exhausted.resource)
        }
    })
}

/// [`reserve`] for one step of the accounted examination; a test may refuse
/// it as capacity in use.
fn reserve_for(step: &'static str, ledger: &Arc<Ledger>, bytes: u64) -> Result<Reservation, ConversionError> {
    #[cfg(test)]
    if stop::reservation_refused(step) {
        return Err(ConversionError::InUse(Resource::CredentialComputations));
    }
    #[cfg(not(test))]
    let _ = step;
    reserve(ledger, bytes)
}

/// What the pre-examination established must be what the full examination
/// found: the same bytes of both files, the same enablement and the same
/// installed computation term, which the examination's allocation carried.
fn confirm_established(established: &scan::Established, examined: &legacy::Examined, facts: &InstallationFacts) -> Result<(), ConversionError> {
    let changed = |object| Err(ConversionError::Source(SourceDefect::Changed(object)));
    if established.enablement != examined.enablement.sha256 {
        return changed(SourceObject::Enablement);
    }
    if established.credential != examined.credential.map(|file| file.sha256) {
        return changed(SourceObject::Credential);
    }
    if established.enabled != examined.authority.enabled {
        return changed(SourceObject::Enablement);
    }
    if established.installed != facts.installed {
        return changed(SourceObject::Credential);
    }
    Ok(())
}

/// The converted authority's own allocation under the approved contract
/// must fit what the deployment's ledger allocates, in every dimension:
/// otherwise conversion would leave an authority that cannot be established
/// normally, so it stops first with the concrete requirement.
fn suitability(ledger: &Arc<Ledger>, authority: &LegacyAuthority, octets: u64) -> Result<(), ConversionError> {
    let capacities = ledger.capacities();
    let available = |resource| capacities.get(resource).total.bytes;
    let count = capacities.get(Resource::CredentialComputations).total.count;
    let required = Allocation::calculate(converted_facts(authority, octets), count).map_err(|error| {
        let resource = match error {
            ServiceError::Unsupported { resource } => resource,
            _ => Resource::CredentialComputations,
        };
        ConversionError::Unsupported { resource, required: u64::MAX, available: available(resource) }
    })?;
    for (resource, required) in [
        (Resource::Authentication, required.authentication.total.bytes),
        (Resource::AuthenticationSettlement, required.settlement.total.bytes),
        (Resource::CredentialComputations, required.computations.total.bytes),
    ] {
        if required > available(resource) {
            return Err(ConversionError::Unsupported { resource, required, available: available(resource) });
        }
    }
    Ok(())
}

/// The facts of the authority conversion establishes from `authority`, of
/// `octets` stored bytes: its sessions sized as the import stores them, its
/// computation from the examined credential's parameters.
fn converted_facts(authority: &LegacyAuthority, octets: u64) -> InstallationFacts {
    let operator = authority.operator.as_ref().map_or(0, |(username, _)| username.len() as u64);
    let session = if authority.enabled { 64 + operator + 43 + 2 * sessions::CANONICAL_LONGEST } else { 0 };
    let sizes = Sizes { authority: octets, session, utf16: false, operator };
    let credential = match &authority.operator {
        Some((_, hash)) if authority.enabled => Credential::Stored(hash),
        _ => Credential::Disabled,
    };
    InstallationFacts::examined(sizes, credential)
}

/// An allocation the approved formulas cannot count for `resource`.
fn uncountable_allocation(error: ServiceError) -> ConversionError {
    let resource = match error {
        ServiceError::Unsupported { resource } => resource,
        _ => Resource::CredentialComputations,
    };
    ConversionError::Unsupported { resource, required: u64::MAX, available: 0 }
}

fn uncountable(ledger: &Arc<Ledger>) -> ConversionError {
    let resource = Resource::CredentialComputations;
    ConversionError::Unsupported { resource, required: u64::MAX, available: ledger.capacities().get(resource).total.bytes }
}

/// An error of opening or reading the prepared store: damage where the
/// store itself is at fault, otherwise the storage failure.
fn prepared_error(error: AuthError) -> ConversionError {
    match error {
        AuthError::Corrupt(_) | AuthError::Inconsistent | AuthError::Questionable { .. } | AuthError::UnsupportedSchema => {
            ConversionError::PreparedAuthority(PreparedDefect::Damaged)
        }
        other => ConversionError::Storage(other),
    }
}

fn publication(step: Step) -> impl Fn(AuthError) -> ConversionError {
    move |error| match error {
        AuthError::Publication(PublicationError::Uncertain(_)) => ConversionError::Uncertain(step),
        other => ConversionError::Storage(other),
    }
}

/// What B2 established.
struct Prepared {
    digest: [u8; 32],
    acquired: [u8; 32],
    counts: Counts,
}

impl Installation {
    /// Converts the outgoing authority, or recovers an interrupted
    /// conversion, from the installation's durable state (see the module
    /// documentation). `handoff` is needed for anything before retirement;
    /// recovery after it rolls forward without it. `ledger` is the
    /// deployment's, whose CredentialComputations capacity is idle while no
    /// authority exists; `now` (milliseconds since the epoch) decides which
    /// sessions have expired.
    pub(crate) fn convert(
        &self,
        handoff: Option<&LegacyHandoff>,
        sources: &Sources<'_>,
        ledger: &Arc<Ledger>,
        now: i64,
    ) -> Result<Converted, ConversionError> {
        match self.standing().map_err(ConversionError::Storage)? {
            Standing::Unconverted | Standing::UnexaminedLegacy => {
                let handoff = handoff.ok_or(ConversionError::HandoffRequired)?;
                self.from_sources(handoff, sources, ledger, now, None)
            }
            Standing::InterruptedPreparation(Origin::Conversion) => {
                let (installation, store) = self.preparing()?;
                match retirement::phase(&self.root, store)? {
                    Phase::Before => {
                        let handoff = handoff.ok_or(ConversionError::HandoffRequired)?;
                        self.from_sources(handoff, sources, ledger, now, Some((installation, store)))
                    }
                    Phase::Retired => self.roll_forward(installation, store, ledger),
                }
            }
            Standing::Established { installation, store } => Err(ConversionError::Established { installation, store }),
            other => Err(ConversionError::Refused(other)),
        }
    }

    /// Recovers a conversion interrupted after its exchange (B3), which rolls
    /// forward without a handoff: the outgoing implementation already refuses
    /// the installation. Its ledger holds exactly the reservation the attempt's
    /// manifest sizes under the approved formula ([`reservation_bytes`]), the
    /// allocation of what is already known; nothing is read before it is
    /// reserved. A conversion interrupted before its exchange needs a fresh
    /// attempt and is refused as [`ConversionError::HandoffRequired`].
    pub(crate) fn recover_conversion(&self) -> Result<Converted, ConversionError> {
        match self.standing().map_err(ConversionError::Storage)? {
            Standing::InterruptedPreparation(Origin::Conversion) => {}
            other => return Err(ConversionError::Refused(other)),
        }
        let (installation, store) = self.preparing()?;
        if retirement::phase(&self.root, store)? == Phase::Before {
            return Err(ConversionError::HandoffRequired);
        }
        let manifest_missing = || ConversionError::Retirement(RetirementDefect::ManifestMissing);
        let namespace = retirement::namespace(&self.root, false)?.ok_or_else(manifest_missing)?;
        let attempt = retirement::attempt(&namespace, store, false)?.ok_or_else(manifest_missing)?;
        let manifest = retirement::manifest(&attempt)?.ok_or_else(manifest_missing)?;
        drop((attempt, namespace));
        let credential_bytes = manifest.credential.map_or(0, |credential| credential.size);
        let resource = Resource::CredentialComputations;
        let unsupported = || ConversionError::Unsupported { resource, required: u64::MAX, available: 0 };
        let bound = authority_bound(credential_bytes).ok_or_else(unsupported)?;
        let reserved = reservation_bytes(manifest.enablement.size, credential_bytes, bound).ok_or_else(unsupported)?;
        let capacity = crate::jobs::resources::Capacity { total: Need::new(1, reserved), protected: Need::default() };
        let ledger = Arc::new(Ledger::new(Capacities::new([(resource, capacity)]), || {}));
        self.roll_forward(installation, store, &ledger)
    }

    /// The outgoing-authority exclusion of every deployment startup, before
    /// the application database is opened by any component: refuses while
    /// another process (a surviving or nonparticipating outgoing web process
    /// among them) holds a conflicting lock of the application database
    /// `database` or of its WAL shared memory ([`probe`]). An absent database
    /// has no holder.
    pub(crate) fn refuse_foreign_database_holders(&self, database: &Path) -> Result<(), ConversionError> {
        probe::refuse_foreign_holders(&self.probe_custody, database)
    }

    /// How many descriptors of this process refer to the object of device
    /// `dev` and inode `ino`, read from the descriptor table as the probe
    /// reads it.
    pub(crate) fn database_descriptors(&self, dev: u64, ino: u64) -> Result<usize, rustix::io::Errno> {
        probe::descriptors_of_object(dev, ino)
    }

    /// The identities of the conversion's preparing evidence.
    fn preparing(&self) -> Result<(Identity, Identity), ConversionError> {
        match evidence::read(&self.root).map_err(ConversionError::Storage)? {
            Some((Evidence::Preparing { installation, store, origin: Origin::Conversion }, _)) => Ok((installation, store)),
            _ => Err(ConversionError::Refused(Standing::Ambiguous(super::Ambiguity::PublicationRemnant))),
        }
    }

    /// A fresh attempt, or the repetition of one interrupted before
    /// retirement (`attempt`: its identities). The repetition removes the
    /// attempt's own preparation only once the reservation covers opening
    /// and examining it and every refusal that needs no preparation (the
    /// probe, the sources, resources, qualification) has passed.
    fn from_sources(
        &self,
        handoff: &LegacyHandoff,
        sources: &Sources<'_>,
        ledger: &Arc<Ledger>,
        now: i64,
        attempt: Option<(Identity, Identity)>,
    ) -> Result<Converted, ConversionError> {
        probe::refuse_foreign_holders(&self.probe_custody, sources.application_database)?;
        let (sized, sizing) = self.sized()?;
        let sizing = sizing.ok_or_else(|| uncountable(ledger))?;
        let reservation = reserve(ledger, sizing.reserved)?;
        let examined = legacy::examine(sized)?;
        self.from_examined(handoff, Examination { examined, sizing, reservation }, sources, ledger, now, attempt)
    }

    /// Opens the legacy files and sizes the attempt before anything is read:
    /// E, K, the bound of A and the reservation (`None`: beyond counting).
    fn sized(&self) -> Result<(legacy::Sized, Option<Sizing>), ConversionError> {
        let sized = legacy::open(&self.root)?;
        let (enablement, credential) = sized.sizes();
        let sizing = authority_bound(credential).and_then(|authority_bound| {
            let reserved = reservation_bytes(enablement, credential, authority_bound)?;
            Some(Sizing { enablement, credential, authority_bound, reserved })
        });
        Ok((sized, sizing))
    }

    /// The operator's exclusive offline conversion (NAA-R11-02-DEP-04
    /// Option A): consumes the installation's existing conversion standing
    /// (MS-DEP04-R4). An outgoing authority is converted, and a conversion
    /// interrupted before its exchange is repeated as the same attempt, each
    /// from the authority examined and accounted by [`Self::examine_exclusively`]
    /// (NAA-R11-02-DEP-02, MS-DEP02-R1) under the operator's `handoff`; one
    /// interrupted after its exchange only rolls forward
    /// ([`Self::recover_conversion`]). An established installation is
    /// refused for good, whatever legacy material reappears, and every other
    /// standing is refused unchanged.
    pub(crate) fn convert_exclusively(
        &self,
        handoff: &LegacyHandoff,
        sources: &Sources<'_>,
        envelope: Envelope,
        now: i64,
    ) -> Result<Exclusive, ConversionError> {
        let attempt = match self.standing().map_err(ConversionError::Storage)? {
            Standing::Unconverted | Standing::UnexaminedLegacy => None,
            Standing::InterruptedPreparation(Origin::Conversion) => {
                let (installation, store) = self.preparing()?;
                if retirement::phase(&self.root, store)? == Phase::Retired {
                    let converted = self.recover_conversion()?;
                    return Ok(Exclusive { converted, disposition: Disposition::RolledForward, accounting: None });
                }
                Some((installation, store))
            }
            Standing::Established { installation, store } => return Err(ConversionError::Established { installation, store }),
            other => return Err(ConversionError::Refused(other)),
        };
        let (examination, ledger, accounting) = self.examine_exclusively(sources, envelope)?;
        let converted = self.from_examined(handoff, examination, sources, &ledger, now, attempt)?;
        let disposition = if attempt.is_some() { Disposition::Repeated } else { Disposition::Converted };
        Ok(Exclusive { converted, disposition, accounting: Some(accounting) })
    }

    /// The accounted legacy examination (NAA-R11-02-DEP-02 Option B,
    /// MS-DEP02-R1, MS-DEP04-R3, refined by A-D02): nothing is read before a
    /// reservation holds it, and each reservation is made in a ledger
    /// carrying the approved allocation of what is already known, never a
    /// fixture or new capacity. Every step runs under the installation's
    /// continuous ownership, after the probe.
    ///
    /// 1. The legacy files are opened and sized, unread. The bounded
    ///    pre-examination's reservation ([`scan_bytes`]) is held in the
    ///    approved allocation of an authority bounded by the sizes with no
    ///    installed computation, while both files are read once through one
    ///    buffer and validated as the full examination validates them
    ///    ([`scan`]), establishing whether authentication is enabled and the
    ///    installed credential's computation term, nothing of either file
    ///    materialized beyond that buffer.
    /// 2. That allocation with the established installed term (none where
    ///    nothing was established) holds the conversion's WP4-D06 reservation
    ///    (`2·C_sql + 4·(E + K) + 5·A + 65,536`, A bounded by K), taken there
    ///    before the pre-examination's is released, while both files are
    ///    read, parsed and validated in full, their sensitive values
    ///    materialized. What was established must be what the full
    ///    examination finds (the same bytes and the same term), or the
    ///    conversion stops as changed.
    /// 3. From the validated authority, the converted authority's own
    ///    approved allocation ([`Allocation::selected`], one computation
    ///    without a deployment aggregate, C4-D05) becomes the conversion's
    ///    ledger, and the same reservation is taken there before the second
    ///    is released. Its computation term is the second's when the term was
    ///    established, and otherwise only larger, so a reservation that fit
    ///    the second fits it.
    ///
    /// Where the term was established, a reservation that the allocation
    /// carrying it cannot hold is the installation's own shortfall
    /// (limitation A), refused before the full examination with that
    /// allocation's capacity; where nothing was established the examination
    /// is held, and refused, as before the refinement. The conversion then
    /// consumes exactly this examined authority (its sources
    /// re-verified by object and content before retirement), with this
    /// reservation, against this ledger, whose `suitability` check is the
    /// accepted one, unchanged.
    fn examine_exclusively(&self, sources: &Sources<'_>, envelope: Envelope) -> Result<(Examination, Arc<Ledger>, Accounting), ConversionError> {
        probe::refuse_foreign_holders(&self.probe_custody, sources.application_database)?;
        let (sized, sizing) = self.sized()?;
        let resource = Resource::CredentialComputations;
        let uncounted = ConversionError::Unsupported { resource, required: u64::MAX, available: 0 };
        let sizing = sizing.ok_or_else(|| uncounted.clone())?;
        let scan_reserved = scan_bytes(sizing.enablement, sizing.credential).ok_or(uncounted)?;
        let bounded = Sizes { authority: sizing.authority_bound, ..Sizes::default() };
        let ledger_of = |allocation: &Allocation| Arc::new(Ledger::new(allocation.apply(Capacities::new([])), || {}));

        let first = Allocation::calculate(InstallationFacts { sizes: bounded, installed: 0 }, 1).map_err(uncountable_allocation)?;
        let first_ledger = ledger_of(&first);
        let scanning = reserve_for("scan", &first_ledger, scan_reserved)?;
        #[cfg(test)]
        stop::step("scan", &[&first_ledger]);
        let established = scan::scan(&sized)?;

        let installed = established.map_or(0, |established| established.installed);
        let examination = Allocation::calculate(InstallationFacts { sizes: bounded, installed }, 1).map_err(uncountable_allocation)?;
        let examination_ledger = ledger_of(&examination);
        let held = reserve_for("examination", &examination_ledger, sizing.reserved)?;
        #[cfg(test)]
        stop::step("examination-received", &[&first_ledger, &examination_ledger]);
        drop(scanning);
        #[cfg(test)]
        stop::step("examination", &[&first_ledger, &examination_ledger]);
        let examined = legacy::examine(sized)?;
        let facts = converted_facts(&examined.authority, authority_octets(&examined.authority));
        if let Some(established) = &established {
            confirm_established(established, &examined, &facts)?;
        }

        let conversion = Allocation::selected(facts, envelope, None).map_err(uncountable_allocation)?;
        let ledger = ledger_of(&conversion);
        let reservation = reserve_for("conversion", &ledger, sizing.reserved)?;
        #[cfg(test)]
        stop::step("conversion-received", &[&examination_ledger, &ledger]);
        drop(held);
        #[cfg(test)]
        stop::step("conversion", &[&examination_ledger, &ledger]);
        let accounting = Accounting {
            sizing: first,
            scan: scan_reserved,
            installed: established.map(|established| established.installed),
            examination,
            conversion,
        };
        Ok((Examination { examined, sizing, reservation }, ledger, accounting))
    }

    /// Converts from the examined authority `examination` holds, under its
    /// reservation in `ledger`.
    fn from_examined(
        &self,
        _handoff: &LegacyHandoff,
        examination: Examination,
        sources: &Sources<'_>,
        ledger: &Arc<Ledger>,
        now: i64,
        attempt: Option<(Identity, Identity)>,
    ) -> Result<Converted, ConversionError> {
        let Examination { examined, sizing, reservation } = examination;
        let database = sources.application_database;
        let authority = &examined.authority;
        suitability(ledger, authority, authority_octets(authority))?;
        let source = if authority.enabled { Some(sessions::Source::open(database)?) } else { None };
        retirement::qualify(&self.root)?;
        #[cfg(test)]
        stop::point(Stop::AfterQualification)?;

        let (installation, store) = match attempt {
            Some((installation, store)) => {
                self.dispose(installation, store)?;
                (installation, store)
            }
            None => self.publish_intent()?,
        };
        #[cfg(test)]
        stop::point(Stop::AfterIntent)?;
        let namespace = retirement::namespace(&self.root, true)?.expect("created when absent");
        let attempt_directory = retirement::attempt(&namespace, store, true)?.expect("created when absent");
        // The directories retirement uses are the qualified placement's.
        retirement::placement(&self.root, &[&namespace, &attempt_directory])?;

        let prepared = self.prepare(installation, store, authority, source.as_ref(), now)?;
        if let Some(source) = source {
            source.close()?;
        }

        #[cfg(test)]
        stop::reverification();
        probe::refuse_foreign_holders(&self.probe_custody, database)?;
        if !legacy::confirm(&self.root, ENABLEMENT, LegacyFile::Enablement, &examined.enablement)? {
            return Err(ConversionError::Source(SourceDefect::Changed(SourceObject::Enablement)));
        }
        let credential_present = match &examined.credential {
            Some(expected) => legacy::confirm(&self.root, CREDENTIAL, LegacyFile::Credential, expected)?,
            None => legacy::size_of(&self.root, CREDENTIAL, LegacyFile::Credential)?.is_some(),
        };
        if credential_present != examined.credential.is_some() {
            return Err(ConversionError::Source(SourceDefect::Changed(SourceObject::Credential)));
        }
        if let Some((operator, _)) = authority.operator.as_ref().filter(|_| authority.enabled) {
            let source = sessions::Source::open(database)?;
            let mut acquired = Sha256::new();
            let counts = source.stream(operator, now, &mut acquired, |_| Ok(()));
            source.close()?;
            let digest: [u8; 32] = acquired.finalize().into();
            if counts?.rows != prepared.counts.rows || digest != prepared.acquired {
                return Err(ConversionError::Source(SourceDefect::Changed(SourceObject::Sessions)));
            }
        }
        self.confirm_prepared(installation, store, &prepared.digest)?;
        let manifest = Manifest {
            installation,
            store,
            enabled: authority.enabled,
            enablement: examined.enablement,
            credential: examined.credential,
            rows: prepared.counts.rows,
            imported: prepared.counts.imported,
            acquired: prepared.acquired,
            prepared: prepared.digest,
        };
        retirement::prepare(&self.root, &namespace, &attempt_directory, &manifest)?;
        #[cfg(test)]
        stop::point(Stop::BeforeRetirement)?;
        probe::refuse_foreign_holders(&self.probe_custody, database)?;

        retirement::exchange(&self.root, &attempt_directory)?;
        #[cfg(test)]
        stop::point(Stop::AfterExchange)?;
        if manifest.credential.is_some() {
            retirement::retire_credential(&self.root, &attempt_directory)?;
        }
        #[cfg(test)]
        stop::point(Stop::AfterCredential)?;

        self.complete(&manifest, &attempt_directory)?;
        drop(reservation);
        Ok(Converted { installation, store, enabled: authority.enabled, sessions: prepared.counts, sizing })
    }

    /// B1: durable conversion intent with fresh identities.
    fn publish_intent(&self) -> Result<(Identity, Identity), ConversionError> {
        let installation = Identity::generate().map_err(ConversionError::Storage)?;
        let store = Identity::generate().map_err(ConversionError::Storage)?;
        let preparing = Evidence::Preparing { installation, store, origin: Origin::Conversion };
        self.published(evidence::publish_first(&self.root, &preparing)).map_err(publication(Step::Intent))?;
        Ok((installation, store))
    }

    /// B2: the prepared authority, committed, reopened and validated.
    fn prepare(
        &self,
        installation: Identity,
        store: Identity,
        authority: &LegacyAuthority,
        source: Option<&sessions::Source>,
        now: i64,
    ) -> Result<Prepared, ConversionError> {
        let enabled = authority.enabled;
        let record = Authority {
            installation,
            store,
            retired: false,
            enabled,
            operator_username: authority.operator.as_ref().filter(|_| enabled).map(|(username, _)| username.clone()),
            password_hash: authority.operator.as_ref().filter(|_| enabled).map(|(_, hash)| String::from(hash.as_str())),
            session_secret: authority.session_secret.as_ref().map(|secret| String::from(secret.as_str())),
            csrf_pepper: String::from(authority.csrf_pepper.as_str()),
            generation: 1,
        };
        if !record.consistent() {
            return Err(ConversionError::Source(SourceDefect::Malformed(LegacyFile::Enablement)));
        }
        drop(self.create_storage().map_err(ConversionError::Storage)?);
        #[cfg(test)]
        stop::point(Stop::DuringPreparation)?;
        let path = self.directory_path.join(DATABASE);
        let mut conn = store::connect(&path, self.interruption.borrow().as_ref()).map_err(ConversionError::Storage)?;
        let mut digest = PreparedDigest::new(&record);
        let mut acquired = Sha256::new();
        let mut failure = None;
        let operator = record.operator_username.clone();
        let outcome = store::establish_with(&mut conn, &record, |tx| {
            let (Some(source), Some(operator)) = (source, operator.as_deref()) else {
                return Ok(Counts::default());
            };
            let failed = |e| store::sqlite(Object::Database, e);
            let mut insert = tx
                .prepare(
                    "INSERT INTO sessions (id, operator_username, csrf_secret, created_at, expires_at, generation)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                )
                .map_err(failed)?;
            let streamed = source.stream(operator, now, &mut acquired, |row| {
                insert
                    .execute(rusqlite::params![row.id, operator, row.csrf.as_str(), row.created_at, row.expires_at])
                    .map_err(|e| ConversionError::Storage(failed(e)))?;
                digest.session(&row.id, operator, &row.csrf, &row.created_at, &row.expires_at, 1);
                #[cfg(test)]
                stop::point(Stop::DuringImport)?;
                Ok(())
            });
            streamed.map_err(|error| {
                failure = Some(error);
                AuthError::Inconsistent
            })
        });
        let counts = match outcome {
            Outcome::Committed(counts) => {
                self.close_checked(conn).map_err(ConversionError::Storage)?;
                counts
            }
            Outcome::RolledBack(error) => {
                self.close_checked(conn).map_err(ConversionError::Storage)?;
                return Err(failure.take().unwrap_or(ConversionError::Storage(error)));
            }
            Outcome::Uncertain(_) => {
                self.fence(Fence::Commit);
                self.close_checked(conn).map_err(ConversionError::Storage)?;
                return Err(ConversionError::Uncertain(Step::Preparation));
            }
        };
        let digest = digest.finish();
        #[cfg(test)]
        stop::point(Stop::AfterCommit)?;
        self.confirm_prepared(installation, store, &digest)?;
        #[cfg(test)]
        stop::point(Stop::AfterValidation)?;
        Ok(Prepared { digest, acquired: acquired.finalize().into(), counts })
    }

    /// Confirms that the authentication store holds exactly the authority
    /// the attempt prepared: the store of these identities, eligible, valid
    /// under the schema, with the recorded digest.
    fn confirm_prepared(&self, installation: Identity, store: Identity, expected: &[u8; 32]) -> Result<(), ConversionError> {
        let missing = ConversionError::PreparedAuthority(PreparedDefect::Missing);
        let Some((directory, _)) = layout::open_directory(&self.root).map_err(prepared_error)? else {
            return Err(missing);
        };
        let contents = layout::contents(&directory).map_err(prepared_error)?;
        if contents.database.is_none() {
            return Err(missing);
        }
        let (conn, shape) = self.open_database(&directory, &contents).map_err(prepared_error)?;
        let result = match (shape, conn.as_ref()) {
            (Shape::Authentication(found), Some(conn)) => {
                if found.installation != installation || found.store != store {
                    Err(ConversionError::PreparedAuthority(PreparedDefect::Foreign))
                } else if found.retired {
                    Err(ConversionError::PreparedAuthority(PreparedDefect::Inconsistent))
                } else {
                    match digest_of(conn, &found) {
                        Ok(digest) if digest == *expected => Ok(()),
                        Ok(_) => Err(ConversionError::PreparedAuthority(PreparedDefect::Inconsistent)),
                        Err(error) => Err(prepared_error(error)),
                    }
                }
            }
            (Shape::Authentication(_), None) | (Shape::Unsupported, _) => {
                Err(ConversionError::PreparedAuthority(PreparedDefect::Damaged))
            }
            (Shape::Foreign, _) => Err(ConversionError::PreparedAuthority(PreparedDefect::Foreign)),
        };
        if let Some(conn) = conn {
            self.close_checked(conn).map_err(ConversionError::Storage)?;
        }
        result
    }

    /// Removes the attempt's own preparation before retirement: its
    /// retirement objects, and the authentication store only where it is
    /// positively the attempt's own and was never activated: a store of the
    /// attempt's identities, or a database that holds nothing at all. The
    /// store exists only because this attempt created it: the preparing
    /// evidence is the conversion's, the installation had no authentication
    /// directory when that evidence was published, and nothing but an owner
    /// of the installation creates one.
    ///
    /// Everything is identified before anything is removed: an unidentified
    /// store or attempt object leaves the whole preparation as it is.
    fn dispose(&self, installation: Identity, store: Identity) -> Result<(), ConversionError> {
        let unidentified = |_| ConversionError::Unidentified(Artifact::Store);
        let Some((directory, _)) = layout::open_directory(&self.root).map_err(unidentified)? else {
            return retirement::dispose(&self.root, store);
        };
        let contents = layout::contents(&directory).map_err(unidentified)?;
        if contents.database.is_some() {
            let empty = !contents.journal
                && layout::lookup(&directory, DATABASE, Object::Database)
                    .map_err(ConversionError::Storage)?
                    .is_some_and(|stat| stat.st_size == 0);
            if !empty {
                let (conn, shape) = self.open_database(&directory, &contents).map_err(unidentified)?;
                let ours = match (&shape, conn.as_ref()) {
                    (Shape::Authentication(found), _) => {
                        found.installation == installation && found.store == store && !found.retired
                    }
                    (Shape::Foreign, Some(conn)) => holds_nothing(conn),
                    _ => false,
                };
                if let Some(conn) = conn {
                    self.close_checked(conn).map_err(ConversionError::Storage)?;
                }
                if !ours {
                    return Err(ConversionError::Unidentified(Artifact::Store));
                }
            }
        }
        retirement::dispose(&self.root, store)?;
        let removal =|errno| ConversionError::Storage(AuthError::Access { object: Object::Directory, errno });
        for name in [JOURNAL, DATABASE] {
            match rustix::fs::unlinkat(&directory, name, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(errno) => return Err(removal(errno)),
            }
        }
        rustix::fs::fsync(&directory).map_err(removal)?;
        drop(directory);
        rustix::fs::unlinkat(&self.root, DIRECTORY, AtFlags::REMOVEDIR).map_err(removal)?;
        rustix::fs::fsync(&self.root).map_err(removal)
    }

    /// Recovery after the exchange: the attempt's manifest governs. The
    /// prepared authority is confirmed before anything else changes, then
    /// the credential's move is completed if it had not happened, and B4
    /// follows.
    fn roll_forward(&self, installation: Identity, store: Identity, ledger: &Arc<Ledger>) -> Result<Converted, ConversionError> {
        let manifest_missing = || ConversionError::Retirement(RetirementDefect::ManifestMissing);
        let namespace = retirement::namespace(&self.root, false)?.ok_or_else(manifest_missing)?;
        let attempt = retirement::attempt(&namespace, store, false)?.ok_or_else(manifest_missing)?;
        let manifest = retirement::manifest(&attempt)?.ok_or_else(manifest_missing)?;
        if manifest.installation != installation || manifest.store != store {
            return Err(ConversionError::Retirement(RetirementDefect::ManifestMismatch));
        }
        let credential_bytes = manifest.credential.map_or(0, |credential| credential.size);
        let bound = authority_bound(credential_bytes).ok_or_else(|| uncountable(ledger))?;
        let reserved = reservation_bytes(manifest.enablement.size, credential_bytes, bound).ok_or_else(|| uncountable(ledger))?;
        let reservation = reserve(ledger, reserved)?;
        retirement::confirm_installed_sentinel(&self.root, store)?;
        self.confirm_prepared(installation, store, &manifest.prepared)?;
        if let Some(expected) = &manifest.credential
            && legacy::confirm(&self.root, CREDENTIAL, LegacyFile::Credential, expected)?
        {
            retirement::retire_credential(&self.root, &attempt)?;
        }
        self.complete(&manifest, &attempt)?;
        drop(reservation);
        Ok(Converted {
            installation,
            store,
            enabled: manifest.enabled,
            sessions: Counts { rows: manifest.rows, imported: manifest.imported, ..Counts::default() },
            sizing: Sizing { enablement: manifest.enablement.size, credential: credential_bytes, authority_bound: bound, reserved },
        })
    }

    /// B4: retirement confirmed, the prepared authority confirmed, Active
    /// evidence published and agreement confirmed on reopening.
    fn complete(&self, manifest: &Manifest, attempt: &OwnedFd) -> Result<(), ConversionError> {
        let (installation, store) = (manifest.installation, manifest.store);
        retirement::confirm_installed_sentinel(&self.root, store)?;
        retirement::confirm_retired(attempt, manifest)?;
        self.confirm_prepared(installation, store, &manifest.prepared)?;
        let preparing = Evidence::Preparing { installation, store, origin: Origin::Conversion };
        let active = Evidence::Active { installation, store };
        self.published(evidence::replace(&self.root, &preparing, &active)).map_err(publication(Step::Activation))?;
        #[cfg(test)]
        stop::point(Stop::AfterActivation)?;
        let opened = self.open().map_err(ConversionError::Storage)?;
        let agrees = {
            let found = opened.opened_authority();
            found.installation == installation && found.store == store && !found.retired && found.enabled == manifest.enabled
        };
        opened.close().map_err(ConversionError::Storage)?;
        if !agrees {
            return Err(ConversionError::PreparedAuthority(PreparedDefect::Inconsistent));
        }
        self.confirm_prepared(installation, store, &manifest.prepared)
    }
}

/// Whether the database `conn` holds nothing: no page, or no schema, no
/// application identifier and no user version (a creation whose first
/// transaction never committed).
fn holds_nothing(conn: &Connection) -> bool {
    let value = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).ok();
    value("PRAGMA page_count") == Some(0)
        || (value("SELECT count(*) FROM sqlite_schema") == Some(0)
            && value("PRAGMA application_id") == Some(0)
            && value("PRAGMA user_version") == Some(0))
}
