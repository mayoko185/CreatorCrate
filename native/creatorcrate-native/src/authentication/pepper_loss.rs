//! Irrecoverable-pepper safe loss (NAA-REC-D07 Option B; NAA-WP7-C-D01 to
//! D10 with supervisory refinements C-R01 to C-R05, as corrected by
//! NAA-WP7-C-C1 after the independent review NAA-WP7-C-R1, and by
//! NAA-WP7-C-C2 under NAA-WP7-C-D11 after NAA-WP7-C-C1-R1): the work of the
//! operator's offline `--examine-pepper-loss` and `--replace-lost-pepper`,
//! under the installation ownership their caller established before
//! anything here runs. It replaces damaged authentication authority whose
//! original pepper the operator declares irrecoverable with fresh authority
//! under a fresh pepper, keeping the installation's identity, the
//! application database and its creation generation, and accounting
//! accurately for what the former pepper's loss ends.
//!
//! **Declaration, not observation.** Irrecoverability is not observable.
//! The system observes damage (the eligible conditions below); the operator
//! declares, separately and explicitly, that the original pepper cannot be
//! recovered. Missing, wrong, damaged or undecryptable recovery material
//! never establishes it, and nothing here reads recovery material. The
//! intent record keeps the declaration (`"declaration":"operator"`) apart
//! from the observed condition.
//!
//! **Assessment** ([`assess`]) reuses the reconstruction's bounded shared
//! classification with every authentication database opened strictly
//! read-only (a hot rollback journal is unresolved, never settled here).
//! Eligible only under trusted version-1 or version-2 `active` evidence with
//! `AuthorityLost`, a corrupt database, inconsistent authority,
//! `MismatchedPepper`, `MismatchedStore` or `RetiredStore`; resumable only
//! under `replacing` evidence whose committed intent exists and agrees with
//! it. Everything else is refused under its own class with nothing
//! changed. The application database is then examined authoritatively and
//! without change ([`crate::persistence::pepper_loss::examine`]: runtime file
//! identity, journal objects, foreign holders, header, schema, logical
//! identity (established, or enrollment required; malformed refuses),
//! generation), after
//! every authentication connection is closed: one SQLite connection at a
//! time. A pending write-ahead log refuses: it is never settled to make an
//! installation eligible.
//!
//! **Reference** ([`reference`]): 64 hex digits of SHA-256 over
//! [`REFERENCE_LABEL`], the exact trusted evidence record, the observed
//! condition, the identity and metadata of the installation root, the
//! authentication directory, its database and journal, the retirement
//! namespace, for a fresh
//! replacement the number of prepared, uncommitted attempts, for a
//! resumption the attempt's directory, retired entry, intent, retirement
//! record and their temporaries, then the application database file and its
//! `-journal`, `-wal` and `-shm` with the same metadata, its runtime file
//! identity, its logical identity's standing (the established identity, or
//! that enrollment is required: the operator never confirms a random value
//! not yet generated; with a pending log, the main file's own), and, when
//! settled, its creation generation, the time-independent ledger accounting
//! and the closure population's digest and counts. It binds the
//! confirmations to that examined state; it is not a bearer credential and
//! holds no secret.
//!
//! **Replacement** ([`replace`]), each step only after the previous one
//! succeeded (C-R02 as corrected by C1 B1):
//!
//! - A/B: the caller's ownership; the assessment and the application
//!   examination repeated, the reference recomputed and every supplied
//!   confirmation required equal to it;
//! - C: preflight with nothing changed: the fresh store identity, the
//!   retirement placement and mount, the replacement's allocation and
//!   reservation and, for enabled mode, the password's terminal entry,
//!   validation and isolated derivation;
//! - C′ (D11.3): a database without a logical identity is enrolled with a
//!   fresh one through the native writer ([`ledger::enroll`]: committed,
//!   closed checked, settled on the same file and verified by authoritative
//!   reopening with the confirmed generation, population and accounting); an
//!   established identity is reused, never replaced. Enrollment is the only
//!   change before D; an interruption after it leaves the original authority
//!   authoritative and the identity for any later attempt, and an uncertain
//!   enrollment stops here, reported, never followed by another identity;
//! - D: the attempt namespace prepared and the complete operator intent
//!   ([`record`]: identities, former binding or its absence, observed
//!   condition, mode and operator, the application database's logical
//!   identity, creation generation, closure selection, population and its
//!   pending and previously closed counts) published and synchronized. Prepared while
//!   `active` stands, it authorizes nothing: an interruption leaves the
//!   original authority authoritative and the prepared attempt inert, kept
//!   and reported; a later replacement uses a new attempt;
//! - E: `active{I,S}` replaced by `replacing{I,S,S',b|none}`: the durable
//!   irreversible commitment and point of no return;
//! - F: the whole `authentication/` directory, if present, renamed without
//!   replacement to `authentication-retired/<S'>/authentication` (never
//!   deleted, its journal with it), both directories synchronized;
//! - G: the D09 retirement-completion record (`reconstruction.json`) of the
//!   actual disposition, published and synchronized;
//! - H: only if separately confirmed, the historical no-effect closure of
//!   exactly the bound population in one writer session
//!   ([`crate::persistence::pepper_loss::close`]), which ends checked and
//!   settled; without closure, the application database is verified
//!   unchanged in identity and generation;
//! - I: the fresh replacement pepper generated (D04), a new store `{I,S'}`
//!   in the committed mode established in one transaction, closed checked,
//!   reopened and verified;
//! - K: `replacing` replaced by version-2 `active{I,S'}` bound to the
//!   replacement pepper: the one transition that changes the operational
//!   binding;
//! - L: the standing re-established as `Established{I,S'}`; the caller
//!   settles, releases and reports, requiring a new verified recovery export
//!   before the operator's explicit restart.
//!
//! **Resumption** is explicit and forward only, from `replacing` evidence;
//! its phase derives from authoritative evidence ([`Phase`], [`plan`]). The
//! committed intent must exist, decode exactly and name the evidence's
//! identities and former binding; without it nothing proceeds and no intent
//! is manufactured from new confirmations. The resumption's mode, operator
//! and closure selection must equal the intent's, and the application
//! database's logical identity, creation generation and (with closure)
//! population digest must equal what it binds, before anything further
//! changes; the runtime file identity is established afresh by each
//! invocation and held for that invocation only, so a restart or remount
//! that changes it does not refuse the same logical database, while another
//! logical identity, or a missing or malformed one, refuses and is never
//! replaced or enrolled after the commitment.
//! Without a valid retirement-completion record `authentication/`, if
//! present, is the original authority, retired (never deleted) unless it is
//! positively a complete replacement `{I,S'}`, which refuses as ambiguous;
//! with one that names the evidence's identities and agrees with the
//! retired entry, `authentication/` is the attempt's own: a complete
//! replacement is kept (its pepper never regenerated), a never-operational
//! one is disposed of after its journal is settled and established again,
//! and anything else refuses. Closure reconciles from the authoritative
//! ledger rows against the bound digest and baseline; a pending application
//! write-ahead log is settled only where it can be the attempt's own
//! interrupted closure (closure selected, retirement complete, no
//! replacement begun), by the closure session itself.
//!
//! **Former recovery exports** ([`superseded`]). After a completed
//! replacement, recovery material whose authentically decrypted pepper
//! yields a former binding that the installation's trusted intent records
//! name is refused as `pepper-declared-lost`; anything else keeps its
//! existing refusal. Only committed intents are reachable from the current
//! store's chain; a prepared, uncommitted intent never is.
//!
//! Every secret is held in fixed or cleared storage (the entries, the
//! credential request and derivation, the fresh pepper and session secret);
//! the stored authority holds them in ordinary strings until dropped, as
//! every establishment does. Complete erasure is not claimed.

pub(crate) mod record;

use std::fmt;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::RenameFlags;
use rustix::io::Errno;
use sha2::Digest as _;
use zeroize::Zeroizing;

use self::record::{Closure, LossRecord};
use super::allocation::{self, CONNECTION_BYTES, InstallationFacts};
use super::conversion::{ConversionError, retirement};
use super::credentials::{self, CredentialText};
use super::evidence::{self, Binding, Evidence, Identity, Record};
use super::launch::Program;
use super::layout::{self, DATABASE, DIRECTORY, JOURNAL, RETIRED};
use super::reconstruction::completion::{self, Disposition};
use super::reconstruction::{self, HOT_JOURNAL, Mode, REFERENCE_BYTES, terminal};
use super::recovery::export::RECOVERY_BYTES;
use super::service::{ServiceError, standing_bytes};
use super::store::{self, Authority, Sizes};
use super::{AuthError, Installation, Object, PublicationError, Standing, standing_name};
use crate::jobs::resources::{Class, Need, Resource};
use crate::persistence::pepper_loss::{self as ledger, Accounting, DatabaseId, DatabaseIdentity, Examined as Application, Refusal, Standing as IdentityStanding, Tally, Written};

/// The reference's domain label.
pub(crate) const REFERENCE_LABEL: &[u8] = b"creatorcrate-pepper-replacement-reference-v1";

/// What the examination holds across the application examination and the
/// reference built from it (NAA-WP7-C-C1 N2): the one connection allowance,
/// the reference's working set and the authoritative access's own.
pub(crate) const EXAMINATION_BYTES: u64 = CONNECTION_BYTES + REFERENCE_BYTES + ledger::WORKING_BYTES;

/// An observed eligible condition (NAA-WP7-C-D02).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
    AuthorityLost,
    Corrupt,
    Inconsistent,
    MismatchedPepper,
    MismatchedStore,
    RetiredStore,
}

impl Condition {
    const ALL: [Condition; 6] = [
        Condition::AuthorityLost,
        Condition::Corrupt,
        Condition::Inconsistent,
        Condition::MismatchedPepper,
        Condition::MismatchedStore,
        Condition::RetiredStore,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Condition::AuthorityLost => "authority-lost",
            Condition::Corrupt => "database-corrupt",
            Condition::Inconsistent => "authority-inconsistent",
            Condition::MismatchedPepper => "mismatched-pepper",
            Condition::MismatchedStore => "mismatched-store",
            Condition::RetiredStore => "retired-store",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Condition> {
        Condition::ALL.into_iter().find(|condition| condition.name() == name)
    }
}

/// The observed condition a resumption's reference names.
const RESUMPTION: &str = "interrupted-pepper-replacement";

/// What `authentication/` holds under `replacing` evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Absent,
    /// The complete replacement `{I,S'}`: its mode and its pepper's binding.
    Replacement { mode: Mode, binding: Binding },
    /// The attempt's own (retirement complete): an empty directory, or an
    /// empty database without a journal.
    Incomplete,
    /// The attempt's own: a database whose interrupted establishment left a
    /// hot journal, unsettled.
    IncompleteJournal,
    /// Anything else: before retirement completed the original authority,
    /// afterwards something unidentified.
    Other,
}

/// A resumption's phase, derived from authoritative evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Phase {
    pub(crate) former: Identity,
    pub(crate) store: Identity,
    pub(crate) former_binding: Option<Binding>,
    pub(crate) retired: bool,
    /// The committed intent, validated against the evidence.
    pub(crate) record: LossRecord,
    /// The retirement-completion record's disposition, validated against
    /// the evidence and the retired entry; `None` while retirement is
    /// incomplete.
    pub(crate) completion: Option<Disposition>,
    pub(crate) found: Found,
}

/// What a resumption (or a fresh replacement) still has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Retire,
    Establish,
    Keep,
}

/// What remains, from the phase alone; ambiguity refuses.
pub(crate) fn plan(phase: &Phase) -> Result<Plan, Failure> {
    match (phase.completion, phase.retired, &phase.found) {
        (None, true, Found::Absent) => Ok(Plan::Retire),
        (None, true, _) => Err(Failure::Ambiguous),
        (None, false, Found::Replacement { .. }) => Err(Failure::Ambiguous),
        (None, false, _) => Ok(Plan::Retire),
        (Some(_), _, Found::Absent | Found::Incomplete | Found::IncompleteJournal) => Ok(Plan::Establish),
        (Some(_), _, Found::Replacement { .. }) => Ok(Plan::Keep),
        (Some(_), _, Found::Other) => Err(Failure::Ambiguous),
    }
}

/// Whether a pending application write-ahead log can be the attempt's own
/// interrupted closure: closure committed, retirement complete, and no
/// replacement begun (its establishment follows only a settled closure).
fn own_journal(phase: &Phase, plan: Plan) -> bool {
    matches!(phase.record.closure, Closure::Close { .. }) && phase.completion.is_some() && plan == Plan::Establish && phase.found == Found::Absent
}

/// Why nothing was replaced, or why the replacement did not complete.
/// Nothing here carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Healthy operational authority, enabled or disabled: never replaced.
    Healthy,
    /// A standing that is not eligible.
    Standing(Standing),
    /// Not established damage: access, permission, outage, contention, an
    /// unsupported schema, damaged evidence or anything else uncertain.
    Storage(AuthError),
    /// The authority's standing depends on a hot rollback journal.
    Unresolved,
    /// The trusted lifecycle evidence is missing, or is not what the
    /// classification found.
    Evidence,
    /// The application database is not eligible as it is, or is not the
    /// one the committed intent binds.
    Application(Refusal),
    /// The application database's creation generation is not the one the
    /// committed intent binds.
    Generation,
    /// A supplied reference differs from the recomputed one.
    Reference,
    /// The requested mode, operator or closure differs from the committed
    /// intent's (or the kept replacement's).
    IntentChanged,
    /// The intent, or what stands at its name, is refused; `Missing` where
    /// `replacing` evidence requires it.
    LossRecord(record::Defect),
    RecordUnpublished(record::Unpublished),
    RecordUncertain(Errno),
    /// The retirement-completion record, or what stands at its name, is
    /// refused.
    RetirementRecord(completion::Defect),
    CompletionUnpublished(completion::Unpublished),
    /// Beside the retired entry, `authentication/` holds something that is
    /// not positively the attempt's own.
    Ambiguous,
    /// The closure population is not the bound one, or is not complete
    /// where it must be.
    Population,
    Closure(String),
    ClosureUncertain(String),
    /// The closure session's checked closure did not leave the database
    /// settled with its identity: nothing may rely on the closure.
    Unsettled(String),
    /// The logical identity's enrollment did not establish it; whether it
    /// wrote anything is the report's progress.
    Enrollment(String),
    /// Whether the logical identity's enrollment committed is not
    /// established: nothing proceeds to the commitment.
    EnrollmentUncertain(String),
    /// A step shared with the reconstruction (resources, placement,
    /// password, entry, computation, establishment).
    Step(reconstruction::Failure),
    Random(Errno),
    Commitment(PublicationError),
    Retirement(Errno),
    RetirementUncertain(Errno),
    Completion(PublicationError),
    Unconfirmed(Standing),
    #[cfg(test)]
    Stopped(stop::Stop),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Healthy => f.write_str("the installation's authentication authority is healthy; its pepper is never replaced (forgotten credentials are the emergency reset)"),
            Failure::Standing(standing) => write!(f, "not eligible for pepper replacement: {}", standing_name(standing)),
            Failure::Storage(error) => write!(f, "not established as damage, so nothing is replaced: {error}"),
            Failure::Unresolved => f.write_str("the authority's standing depends on a hot rollback journal, which this read-only inspection does not settle; nothing was changed"),
            Failure::Evidence => f.write_str("the trusted lifecycle evidence is missing or is not the evidence the examination found; missing identity is a separate condition"),
            Failure::Application(refusal) => write!(f, "{refusal}"),
            Failure::Generation => f.write_str("the application database's creation generation is not the one the committed intent binds"),
            Failure::Reference => f.write_str("a supplied reference does not match the installation as examined now; examine it again and confirm the new reference"),
            Failure::IntentChanged => f.write_str("the committed intent holds another mode, operator or closure selection; it is never changed by renewed confirmations"),
            Failure::LossRecord(record::Defect::Missing) => f.write_str("the replacement is committed but its durable intent is missing; nothing proceeds and no intent is manufactured; left as it is for the operator"),
            Failure::LossRecord(defect) => write!(f, "the committed intent is inconsistent or ambiguous ({defect:?}); left as it is for the operator"),
            Failure::RecordUnpublished(reason) => write!(f, "the intent was not published: {reason:?}"),
            Failure::RecordUncertain(errno) => write!(f, "whether a record was durably published is not known: {errno}"),
            Failure::RetirementRecord(defect) => write!(f, "the retirement-completion record is inconsistent or ambiguous ({defect:?}); left as it is for the operator"),
            Failure::CompletionUnpublished(reason) => write!(f, "the retirement-completion record was not published: {reason:?}"),
            Failure::Ambiguous => f.write_str("authentication/ holds something not positively the attempt's own; left as it is for the operator"),
            Failure::Population => f.write_str("the creation operations to close are not exactly the confirmed population; nothing outside it is closed"),
            Failure::Closure(error) => write!(f, "historical closure stopped: {error}"),
            Failure::ClosureUncertain(error) => write!(f, "whether a historical closure page committed is not known: {error}"),
            Failure::Unsettled(error) => write!(f, "the historical closure is not verified: {error}"),
            Failure::Enrollment(error) => write!(f, "the application database's logical identity was not established: {error}"),
            Failure::EnrollmentUncertain(error) => write!(f, "{error}; nothing was committed and no other identity is written: examine the installation again"),
            Failure::Step(failure) => write!(f, "{failure}"),
            Failure::Random(errno) => write!(f, "the kernel's random source failed: {errno}"),
            Failure::Commitment(error) => write!(f, "the replacement was not committed: {error:?}"),
            Failure::Retirement(errno) => write!(f, "the former authority was not retired: {errno}"),
            Failure::RetirementUncertain(errno) => write!(f, "whether the former authority was durably retired is not known: {errno}"),
            Failure::Completion(error) => write!(f, "the replacement was not published active: {error:?}"),
            Failure::Unconfirmed(standing) => write!(f, "the re-examination found {}", standing_name(standing)),
            #[cfg(test)]
            Failure::Stopped(stop) => write!(f, "interrupted at {stop:?}"),
        }
    }
}

impl Failure {
    /// The refusal's class, as the report names it.
    pub(crate) fn class(&self) -> &'static str {
        match self {
            Failure::Healthy => "healthy-authority",
            Failure::Standing(Standing::ForeignStore) => "foreign-store",
            Failure::Standing(Standing::Unconverted | Standing::UnexaminedLegacy) => "legacy-unconverted",
            Failure::Standing(Standing::Absent | Standing::Ambiguous(_)) => "missing-trusted-evidence",
            Failure::Standing(Standing::InterruptedPreparation(_)) => "interrupted-preparation",
            Failure::Standing(Standing::InterruptedReconstruction) => "interrupted-reconstruction",
            Failure::Standing(_) => "not-eligible",
            Failure::Storage(AuthError::UnsupportedSchema) => "unsupported-schema",
            Failure::Storage(AuthError::Evidence(_)) | Failure::Evidence => "damaged-evidence",
            Failure::Storage(AuthError::Ownership(_)) => "ownership",
            Failure::Storage(_) => "unavailable",
            Failure::Unresolved => "unresolved-journal",
            Failure::Application(Refusal::Unavailable(_)) => "application-database-unavailable",
            Failure::Application(Refusal::Pending) => "application-journal-pending",
            Failure::Application(Refusal::RollbackJournal) => "application-journal-unresolved",
            Failure::Application(Refusal::Holder(_)) => "application-database-held",
            Failure::Application(Refusal::Changed) => "application-database-changed",
            Failure::Application(Refusal::Identity) => "application-database-identity-mismatch",
            Failure::Application(Refusal::InvalidIdentity) => "application-database-identity-invalid",
            Failure::Application(_) | Failure::Generation => "application-database-ineligible",
            Failure::Enrollment(_) => "identity-enrollment-failed",
            Failure::EnrollmentUncertain(_) => "uncertain",
            Failure::Reference => "stale-reference",
            Failure::IntentChanged => "intent-changed",
            Failure::LossRecord(record::Defect::Missing) => "missing-intent",
            Failure::LossRecord(_) | Failure::RetirementRecord(_) | Failure::Ambiguous => "ambiguous-replacement",
            Failure::Population => "population-changed",
            Failure::Unsettled(_) => "application-journal-unsettled",
            Failure::Step(reconstruction::Failure::Password(_)) => "invalid-password",
            Failure::Step(reconstruction::Failure::Entry(terminal::EntryError::NoTerminal(_))) => "no-terminal",
            Failure::Step(reconstruction::Failure::Entry(_)) => "entry-cancelled",
            Failure::Step(reconstruction::Failure::Placement(_)) => "placement",
            Failure::Step(reconstruction::Failure::Computation(_)) => "computation-failed",
            Failure::Step(reconstruction::Failure::Resources(_)) | Failure::Random(_) => "unavailable",
            Failure::Step(_) => "failed",
            Failure::RecordUnpublished(_)
            | Failure::CompletionUnpublished(_)
            | Failure::Closure(_)
            | Failure::Commitment(_)
            | Failure::Retirement(_)
            | Failure::Completion(_)
            | Failure::Unconfirmed(_) => "failed",
            Failure::RecordUncertain(_) | Failure::ClosureUncertain(_) | Failure::RetirementUncertain(_) => "uncertain",
            #[cfg(test)]
            Failure::Stopped(_) => "stopped",
        }
    }

    /// Whether an outcome of this failure is not known.
    pub(crate) fn uncertain(&self) -> bool {
        matches!(self, Failure::RecordUncertain(_) | Failure::ClosureUncertain(_) | Failure::RetirementUncertain(_) | Failure::EnrollmentUncertain(_))
            || matches!(self, Failure::Commitment(PublicationError::Uncertain(_)) | Failure::Completion(PublicationError::Uncertain(_)))
            || matches!(self, Failure::Step(reconstruction::Failure::Establishment(AuthError::UncertainCommit)))
    }
}

/// How far a replacement got: the durable progress the report states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Progress {
    /// Nothing was changed by this invocation.
    Unchanged,
    /// Whether this invocation enrolled the application database's logical
    /// identity is not established; nothing else changed.
    EnrollmentUncertain,
    /// This invocation durably enrolled the application database's logical
    /// identity (its one reserved metadata entry) and changed nothing else:
    /// the original authority remains authoritative and a later attempt
    /// reuses the identity.
    Enrolled,
    /// The attempt namespace and, possibly, the intent were prepared while
    /// `active` stands: no commitment, and the original authority remains
    /// authoritative; the prepared attempt is inert and kept.
    Prepared,
    CommitmentUncertain,
    /// `replacing` evidence is durable: the point of no return.
    Committed,
    /// The retirement-completion record is durable: the former authority is
    /// retired, or there was none to retire.
    Retired,
    /// The confirmed closure population is closed and verified settled.
    Closed,
    /// The replacement store is established and verified.
    Established,
    CompletionUncertain,
    /// `active` evidence names the replacement and its binding.
    Active,
    /// The re-examination established the replacement.
    Confirmed,
}

impl Progress {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Progress::Unchanged => "nothing-changed",
            Progress::EnrollmentUncertain => "identity-enrollment-uncertain",
            Progress::Enrolled => "identity-enrolled",
            Progress::Prepared => "intent-prepared",
            Progress::CommitmentUncertain => "commitment-uncertain",
            Progress::Committed => "committed",
            Progress::Retired => "retired",
            Progress::Closed => "closed",
            Progress::Established => "replacement-established",
            Progress::CompletionUncertain => "completion-uncertain",
            Progress::Active => "active",
            Progress::Confirmed => "confirmed",
        }
    }
}

/// What an examination established. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Examination {
    pub(crate) installation: Option<Identity>,
    pub(crate) standing: Option<String>,
    pub(crate) version: Option<u8>,
    pub(crate) condition: Option<Condition>,
    pub(crate) resumable: bool,
    pub(crate) phase: Option<Phase>,
    /// The trusted evidence's operational binding (version 2 `active`).
    pub(crate) binding: Option<Binding>,
    pub(crate) application: Option<Application>,
    pub(crate) reference: Option<String>,
    /// Prepared, uncommitted attempts for the current store: inert, kept.
    pub(crate) prepared: u64,
    /// For healthy authority produced by a completed replacement: its intent
    /// and its retirement disposition.
    pub(crate) completed: Option<LossRecord>,
    pub(crate) completed_retirement: Option<Disposition>,
    pub(crate) failure: Option<Failure>,
}

impl Examination {
    fn new() -> Examination {
        Examination {
            installation: None,
            standing: None,
            version: None,
            condition: None,
            resumable: false,
            phase: None,
            binding: None,
            application: None,
            reference: None,
            prepared: 0,
            completed: None,
            completed_retirement: None,
            failure: None,
        }
    }

    /// The accounting, when the application database was read.
    pub(crate) fn accounting(&self) -> Option<&Accounting> {
        match &self.application {
            Some(Application::Settled { accounting, .. }) => Some(accounting),
            _ => None,
        }
    }
}

/// The operator's replacement request.
pub(crate) struct Request<'a> {
    /// The configured application database.
    pub(crate) database: &'a Path,
    pub(crate) mode: Mode,
    /// (A) the declaration that the original pepper is irrecoverable.
    pub(crate) declaration: &'a str,
    /// (B) the acknowledgement of permanent historical ownership and
    /// capability loss.
    pub(crate) acknowledgement: &'a str,
    /// (C) the authorization of replacement authority.
    pub(crate) confirmation: &'a str,
    /// Required exactly for disabled mode.
    pub(crate) disabled: Option<&'a str>,
    /// Present exactly when historical no-effect closure is authorized.
    pub(crate) closure: Option<&'a str>,
    pub(crate) entry: &'a mut dyn FnMut() -> Result<(CredentialText, CredentialText), terminal::EntryError>,
    pub(crate) program: &'a Program,
    /// The clock, epoch milliseconds.
    pub(crate) now: &'a dyn Fn() -> i64,
}

/// What a replacement established. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) examination: Examination,
    pub(crate) progress: Progress,
    pub(crate) store: Option<Identity>,
    pub(crate) retired: Option<PathBuf>,
    /// A resumption completed a replacement an earlier attempt established.
    pub(crate) kept: bool,
    /// The confirmed closure selection, once known.
    pub(crate) closure: Option<Closure>,
    /// The closure accounting (N1), once a closure session ran.
    pub(crate) closed: Option<Tally>,
    /// The replacement's new trusted binding, once published.
    pub(crate) binding: Option<Binding>,
    /// The logical identity this invocation durably enrolled (D11.3), or,
    /// with [`Progress::EnrollmentUncertain`], the one it proposed.
    pub(crate) enrolled: Option<DatabaseIdentity>,
    /// The application database's logical identity the intent binds, once
    /// established.
    pub(crate) database: Option<DatabaseIdentity>,
    pub(crate) failure: Option<Failure>,
}

/// Test-only interruption points, armed per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stop {
        BeforeEnrollment,
        AfterEnrollment,
        BeforePreparation,
        AfterAttempt,
        IntentTemporary,
        IntentUncertain,
        AfterIntent,
        AfterCommitment,
        BeforeRename,
        AfterRename,
        BeforeCompletion,
        AfterRetirement,
        AfterClosure,
        AfterPepper,
        AfterEstablishment,
        BeforeActive,
        AfterActive,
    }

    thread_local! {
        static ARMED: Cell<Option<Stop>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(stop: Stop) {
        ARMED.with(|armed| armed.set(Some(stop)));
    }

    pub(super) fn point(stop: Stop) -> Result<(), super::Failure> {
        if ARMED.with(Cell::get) == Some(stop) {
            ARMED.with(|armed| armed.set(None));
            return Err(super::Failure::Stopped(stop));
        }
        Ok(())
    }
}

/// The installation owner's exclusion facilities, lent to the application
/// database's authoritative access: the conversion's foreign-holder probe
/// (its descriptor custody the owner's) and the descriptor-table count of
/// the file-identity continuity check.
struct Exclusion<'a>(&'a Installation);

impl ledger::Custody for Exclusion<'_> {
    fn refuse_holders(&self, path: &Path) -> Result<(), Refusal> {
        match self.0.refuse_foreign_database_holders(path) {
            Ok(()) => Ok(()),
            Err(error @ ConversionError::ForeignHolder { .. }) => Err(Refusal::Holder(error.to_string())),
            // Not inspectable (access, a fenced or withheld probe): never a
            // holder established, never examined past.
            Err(error) => Err(Refusal::Unavailable(error.to_string())),
        }
    }

    fn descriptors(&self, id: DatabaseId) -> Result<usize, String> {
        self.0.database_descriptors(id.device, id.inode).map_err(|errno| errno.to_string())
    }
}

/// What the assessment established.
enum Assessed {
    Healthy { store: Identity },
    Eligible { installation: Identity, record: Record, condition: Condition },
    Resumable { installation: Identity, record: Record, phase: Phase },
}

/// Classifies the installation and reads its trusted evidence, every
/// authentication database opened strictly read-only.
fn assess(installation: &Installation, report: &mut Examination) -> Result<Assessed, Failure> {
    installation.inspect_only(true);
    let assessed = assess_inspecting(installation, report);
    installation.inspect_only(false);
    assessed
}

/// What the classification observed.
enum Observed {
    Healthy(Identity, Identity),
    Damaged(Condition),
    Interrupted,
    Unresolved,
}

fn assess_inspecting(installation: &Installation, report: &mut Examination) -> Result<Assessed, Failure> {
    installation.admissible().map_err(Failure::Storage)?;
    let classified = reconstruction::classify(installation).map_err(Failure::Step)?;
    report.standing = Some(match &classified {
        Ok(standing) => standing_name(standing).to_owned(),
        Err(AuthError::Corrupt(Object::Database)) => "database corrupt".to_owned(),
        Err(AuthError::Inconsistent) => "authority inconsistent".to_owned(),
        Err(error) if *error == HOT_JOURNAL => "unresolved (hot rollback journal)".to_owned(),
        Err(error) => format!("not established ({error})"),
    });
    let observed = match &classified {
        Ok(Standing::Established { installation, store }) => Observed::Healthy(*installation, *store),
        Ok(Standing::AuthorityLost { .. }) => Observed::Damaged(Condition::AuthorityLost),
        Ok(Standing::MismatchedPepper) => Observed::Damaged(Condition::MismatchedPepper),
        Ok(Standing::MismatchedStore) => Observed::Damaged(Condition::MismatchedStore),
        Ok(Standing::RetiredStore) => Observed::Damaged(Condition::RetiredStore),
        Ok(Standing::InterruptedPepperReplacement) => Observed::Interrupted,
        Ok(other) => return Err(Failure::Standing(other.clone())),
        Err(AuthError::Corrupt(Object::Database)) => Observed::Damaged(Condition::Corrupt),
        Err(AuthError::Inconsistent) => Observed::Damaged(Condition::Inconsistent),
        Err(error) if *error == HOT_JOURNAL => Observed::Unresolved,
        Err(error) => return Err(Failure::Storage(error.clone())),
    };
    let record = match evidence::read_record(&installation.root).map_err(Failure::Storage)? {
        Some((record, _)) => record,
        None => return Err(Failure::Evidence),
    };
    report.installation = Some(record.evidence.installation());
    report.version = Some(record.version());
    report.binding = record.binding;
    match (observed, record.evidence.clone()) {
        (Observed::Unresolved, _) => Err(Failure::Unresolved),
        (Observed::Healthy(i, s), Evidence::Active { installation: e, store: t }) if i == e && s == t => Ok(Assessed::Healthy { store: s }),
        (Observed::Damaged(condition), Evidence::Active { installation: i, .. }) => {
            report.condition = Some(condition);
            Ok(Assessed::Eligible { installation: i, record, condition })
        }
        (Observed::Interrupted, Evidence::Replacing { installation: i, former, store, former_binding }) => {
            report.resumable = true;
            let phase = derive_phase(installation, i, former, store, former_binding)?;
            report.condition = Some(phase.record.condition);
            report.phase = Some(phase.clone());
            Ok(Assessed::Resumable { installation: i, record, phase })
        }
        _ => Err(Failure::Evidence),
    }
}

/// The attempt directory `authentication-retired/<store>/`, if it exists.
fn attempt_directory(root: &OwnedFd, store: Identity) -> Result<Option<OwnedFd>, Failure> {
    let placement = |error| Failure::Step(reconstruction::Failure::Placement(error));
    let Some(namespace) = retirement::namespace(root, false).map_err(placement)? else {
        return Ok(None);
    };
    retirement::attempt(&namespace, store, false).map_err(placement)
}

/// Reads one record-sized file within the recovery working set's term,
/// which this procedure never uses for recovery material.
fn held_read<T>(read: impl FnOnce() -> T) -> Result<T, Failure> {
    let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
    let _held = allocation::held(empty, RECOVERY_BYTES).map_err(|error| Failure::Step(reconstruction::Failure::Resources(error)))?;
    Ok(read())
}

/// The resumption's phase under `replacing{I, former, store, b}`: the
/// committed intent first (required), then the retirement-completion
/// record. Inspection only; nothing is synchronized or changed.
fn derive_phase(installation: &Installation, identity: Identity, former: Identity, store: Identity, former_binding: Option<Binding>) -> Result<Phase, Failure> {
    let missing = Failure::LossRecord(record::Defect::Missing);
    let Some(attempt) = attempt_directory(&installation.root, store)? else {
        return Err(missing);
    };
    let retired = layout::lookup(&attempt, DIRECTORY, Object::Directory).map_err(Failure::Storage)?.is_some();
    let Some(intent) = held_read(|| record::read(&attempt))?.map_err(Failure::LossRecord)? else {
        return Err(missing);
    };
    if (intent.installation, intent.former, intent.store) != (identity, former, store) || intent.former_binding != former_binding {
        return Err(Failure::LossRecord(record::Defect::Foreign));
    }
    let completion = match held_read(|| completion::read(&attempt))?.map_err(Failure::RetirementRecord)? {
        None => None,
        Some(found) => {
            if (found.installation, found.former, found.store) != (identity, former, store) {
                return Err(Failure::RetirementRecord(completion::Defect::Foreign));
            }
            if retired != (found.disposition == Disposition::Retired) {
                return Err(Failure::RetirementRecord(completion::Defect::Contradicted));
            }
            Some(found.disposition)
        }
    };
    let found = identify(installation, identity, store, former_binding, completion.is_some())?;
    Ok(Phase { former, store, former_binding, retired, record: intent, completion, found })
}

/// The prepared, uncommitted attempts for the installation `identity`
/// whose current store is `current`: attempt directories whose valid intent
/// names this installation and `current` as the store it would replace.
/// Under `active{identity, current}` none of them was committed (a
/// committed one would stand as `replacing`, or have produced another
/// store). Inspection only; bounded by the namespace's entries; anything
/// unreadable is not counted.
fn prepared_attempts(installation: &Installation, identity: Identity, current: Identity) -> Result<u64, Failure> {
    let placement = |error| Failure::Step(reconstruction::Failure::Placement(error));
    let Some(namespace) = retirement::namespace(&installation.root, false).map_err(placement)? else {
        return Ok(0);
    };
    let listing = rustix::fs::Dir::read_from(&namespace).map_err(|errno| Failure::Storage(AuthError::Access { object: Object::Root, errno }))?;
    let mut prepared = 0;
    for entry in listing {
        let Ok(entry) = entry else { continue };
        let Some(store) = entry.file_name().to_str().ok().and_then(Identity::parse) else { continue };
        let Ok(Some(attempt)) = retirement::attempt(&namespace, store, false) else { continue };
        if let Ok(Some(intent)) = held_read(|| record::read(&attempt))? {
            if intent.installation == identity && intent.former == current && intent.store == store {
                prepared += 1;
            }
        }
    }
    Ok(prepared)
}

/// Identifies what `authentication/` holds under `replacing` evidence,
/// opening a database only strictly read-only. With `attributable` (a
/// valid retirement-completion record exists) it is the attempt's own;
/// otherwise it is the
/// original authority, examined only to refuse retiring a complete
/// replacement as the original, and never opened beside a journal.
fn identify(installation: &Installation, identity: Identity, store: Identity, former_binding: Option<Binding>, attributable: bool) -> Result<Found, Failure> {
    let storage = Failure::Storage;
    let Some((directory, _)) = layout::open_directory(&installation.root).map_err(storage)? else {
        return Ok(Found::Absent);
    };
    let contents = match layout::contents(&directory) {
        Ok(contents) => contents,
        Err(AuthError::Questionable { .. }) => return Ok(Found::Other),
        Err(error) => return Err(storage(error)),
    };
    let own = |found: Found| if attributable { found } else { Found::Other };
    let Some(_) = contents.database else {
        return Ok(if contents.journal { Found::Other } else { own(Found::Incomplete) });
    };
    let size = layout::lookup(&directory, DATABASE, Object::Database).map_err(storage)?.map(|stat| stat.st_size);
    if !contents.journal && size == Some(0) {
        return Ok(own(Found::Incomplete));
    }
    if contents.journal && !attributable {
        return Ok(Found::Other);
    }
    let resources = |error| Failure::Step(reconstruction::Failure::Resources(error));
    let opened = (|| {
        let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
        let header = allocation::held(empty, CONNECTION_BYTES).map_err(resources)?;
        installation.limit_opening(Some(0));
        let first = installation.open_database(&directory, &contents);
        drop(header);
        let bytes = match first {
            Err(AuthError::Oversized { bytes }) => bytes,
            Ok((conn, shape)) => {
                if let Some(conn) = conn {
                    installation.close_checked(conn).map_err(storage)?;
                }
                return Ok(Ok(shape));
            }
            Err(error) => return Ok(Err(error)),
        };
        let need = CONNECTION_BYTES
            .checked_add(standing_bytes(bytes))
            .ok_or(resources(ServiceError::Unsupported { resource: crate::jobs::resources::Resource::Authentication }))?;
        let facts = InstallationFacts { sizes: Sizes { authority: bytes, ..Sizes::default() }, installed: 0 };
        let _held = allocation::held(facts, need).map_err(resources)?;
        installation.limit_opening(Some(bytes));
        let contents = layout::contents(&directory).map_err(storage)?;
        Ok(installation.open_database(&directory, &contents).and_then(|(conn, shape)| {
            if let Some(conn) = conn {
                installation.close_checked(conn)?;
            }
            Ok(shape)
        }))
    })();
    installation.limit_opening(None);
    match opened? {
        Ok(store::Shape::Authentication(found))
            if !contents.journal && found.installation == identity && found.store == store && !found.retired =>
        {
            let binding = Binding::compute(&found.csrf_pepper, identity);
            let mode = match (&found.enabled, &found.operator_username) {
                (true, Some(username)) => Mode::Enabled { username: username.clone() },
                (false, None) => Mode::Disabled,
                _ => return Ok(Found::Other),
            };
            match binding {
                // A replacement never holds the former pepper.
                Some(binding) if !former_binding.is_some_and(|former| former.matches(&binding)) => Ok(Found::Replacement { mode, binding }),
                _ => Ok(Found::Other),
            }
        }
        Err(error) if error == HOT_JOURNAL => Ok(own(Found::IncompleteJournal)),
        Ok(_) | Err(AuthError::Corrupt(_) | AuthError::Inconsistent | AuthError::Questionable { .. }) => Ok(Found::Other),
        Err(error) => Err(storage(error)),
    }
}

/// One path's identity and metadata for the reference.
fn describe_path(hasher: &mut sha2::Sha256, name: &[u8], path: &Path) {
    use std::os::unix::fs::MetadataExt as _;
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name);
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            hasher.update([1]);
            for value in [
                meta.dev(),
                meta.ino(),
                u64::from(meta.mode()),
                meta.size(),
                meta.mtime() as u64,
                meta.mtime_nsec() as u64,
                meta.ctime() as u64,
                meta.ctime_nsec() as u64,
            ] {
                hasher.update(value.to_le_bytes());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => hasher.update([0]),
        Err(error) => {
            hasher.update([2]);
            hasher.update(error.raw_os_error().unwrap_or(0).to_le_bytes());
        }
    }
}

/// The replacement reference (see the module documentation).
fn reference(installation: &Installation, record: &Record, observed: &str, store: Option<Identity>, prepared: u64, database: &Path, application: &Application) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(REFERENCE_LABEL);
    let encoded = record.encode();
    hasher.update((encoded.len() as u64).to_le_bytes());
    hasher.update(encoded.as_bytes());
    hasher.update((observed.len() as u64).to_le_bytes());
    hasher.update(observed.as_bytes());
    reconstruction::describe(&mut hasher, b"root", &installation.root, ".");
    reconstruction::describe(&mut hasher, b"directory", &installation.root, DIRECTORY);
    let flags = rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC;
    match rustix::fs::openat(&installation.root, DIRECTORY, flags, rustix::fs::Mode::empty()) {
        Ok(directory) => {
            reconstruction::describe(&mut hasher, b"database", &directory, DATABASE);
            reconstruction::describe(&mut hasher, b"journal", &directory, JOURNAL);
        }
        Err(errno) => hasher.update(errno.raw_os_error().to_le_bytes()),
    }
    // Any attempt prepared since (a new attempt directory changes the
    // namespace) makes the examined reference stale.
    reconstruction::describe(&mut hasher, b"namespace", &installation.root, RETIRED);
    match store {
        None => hasher.update(prepared.to_le_bytes()),
        Some(store) => {
            let attempt = format!("{RETIRED}/{}", store.hex());
            reconstruction::describe(&mut hasher, b"attempt", &installation.root, &attempt);
            for (name, path) in [
                (&b"retired"[..], DIRECTORY),
                (b"intent", record::NAME),
                (b"intent-temporary", record::TEMPORARY),
                (b"retirement-record", completion::NAME),
                (b"retirement-record-temporary", completion::TEMPORARY),
            ] {
                reconstruction::describe(&mut hasher, name, &installation.root, &format!("{attempt}/{path}"));
            }
        }
    }
    describe_path(&mut hasher, b"application-database", database);
    for (name, suffix) in [(&b"application-journal"[..], "-journal"), (b"application-wal", "-wal"), (b"application-shm", "-shm")] {
        let mut sibling = database.as_os_str().to_owned();
        sibling.push(suffix);
        describe_path(&mut hasher, name, Path::new(&sibling));
    }
    let id = application.id();
    hasher.update(id.device.to_le_bytes());
    hasher.update(id.inode.to_le_bytes());
    // The logical identity's standing: an operator confirms an established
    // identity, or that one is to be enrolled, never a value not yet
    // generated.
    match application.identity() {
        IdentityStanding::Established(identity) => {
            hasher.update([1]);
            hasher.update(identity.bytes());
        }
        IdentityStanding::Absent => hasher.update([0]),
    }
    match application {
        Application::Pending { .. } => hasher.update([0]),
        Application::Settled { generation, accounting: a, population, .. } => {
            hasher.update([1]);
            hasher.update(generation.as_bytes());
            // Time-independent facts only: an unused ticket's expiry or an
            // Undo receipt's lapse does not change what is confirmed.
            for value in [
                a.issued + a.issued_expired,
                a.accepted_closable,
                a.accepted_preserved,
                a.committed,
                a.rejected,
                a.closed,
                a.closed_after_loss,
                a.historical,
                a.native_unsettled,
                population.pending,
                population.closed,
            ] {
                hasher.update(value.to_le_bytes());
            }
            hasher.update(population.digest);
        }
    }
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Requires the application database to be what the committed intent
/// binds: its logical identity always (with a pending log, the main file's
/// own, a necessary condition the closure session confirms against the
/// log-inclusive state), and once settled its creation generation and,
/// with closure, its population digest. The runtime file identity is this
/// invocation's own and is never compared with an earlier one.
fn validate_intent(intent: &LossRecord, application: &Application) -> Result<(), Failure> {
    if application.identity() != IdentityStanding::Established(intent.database) {
        return Err(Failure::Application(Refusal::Identity));
    }
    if let Application::Settled { generation, population, .. } = application {
        if *generation != intent.generation {
            return Err(Failure::Generation);
        }
        if let Closure::Close { population: bound, .. } = intent.closure {
            if population.digest != bound {
                return Err(Failure::Population);
            }
        }
    }
    Ok(())
}

fn resources(error: ServiceError) -> Failure {
    Failure::Step(reconstruction::Failure::Resources(error))
}

/// The operator's examination (`--examine-pepper-loss`): never changes
/// authentication authority, lifecycle evidence or the application
/// database.
pub(crate) fn examine(installation: &Installation, database: &Path, now: i64) -> Examination {
    let mut report = Examination::new();
    if let Err(failure) = examine_into(installation, database, now, &mut report) {
        report.failure = Some(failure);
    }
    report
}

fn examine_into(installation: &Installation, database: &Path, now: i64, report: &mut Examination) -> Result<(), Failure> {
    let assessed = assess(installation, report)?;
    let custody = Exclusion(installation);
    let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
    match assessed {
        Assessed::Healthy { store } => {
            // A completed replacement is reported with its intent, its
            // retirement and the live ledger; nothing about it authorizes
            // anything.
            if let Some(attempt) = attempt_directory(&installation.root, store)? {
                report.completed = held_read(|| record::read(&attempt))?.ok().flatten();
                report.completed_retirement = held_read(|| completion::read(&attempt))?.ok().flatten().map(|found| found.disposition);
            }
            if report.completed.is_some() {
                let _held = allocation::held(empty, EXAMINATION_BYTES).map_err(resources)?;
                report.application = ledger::examine(database, now, &custody, false).ok();
            }
            Err(Failure::Healthy)
        }
        Assessed::Eligible { installation: identity, record, condition } => {
            let Evidence::Active { store, .. } = record.evidence else { return Err(Failure::Evidence) };
            report.prepared = prepared_attempts(installation, identity, store)?;
            // N2: one reservation over the examination and the reference.
            let _held = allocation::held(empty, EXAMINATION_BYTES).map_err(resources)?;
            let application = ledger::examine(database, now, &custody, false).map_err(Failure::Application)?;
            report.reference = Some(reference(installation, &record, condition.name(), None, report.prepared, database, &application));
            report.application = Some(application);
            Ok(())
        }
        Assessed::Resumable { record, phase, .. } => {
            let plan = plan(&phase)?;
            let _held = allocation::held(empty, EXAMINATION_BYTES).map_err(resources)?;
            let application = ledger::examine(database, now, &custody, own_journal(&phase, plan)).map_err(Failure::Application)?;
            report.application = Some(application.clone());
            validate_intent(&phase.record, &application)?;
            report.reference = Some(reference(installation, &record, RESUMPTION, Some(phase.store), 0, database, &application));
            Ok(())
        }
    }
}

/// The operator's entered, validated and derived credential (enabled mode).
fn prepare_credential(request: &mut Request<'_>, ledger: &std::sync::Arc<crate::jobs::resources::Ledger>) -> Result<Option<Zeroizing<String>>, Failure> {
    if request.mode == Mode::Disabled {
        return Ok(None);
    }
    let (password, confirmation) = (request.entry)().map_err(|error| Failure::Step(reconstruction::Failure::Entry(error)))?;
    let problems = credentials::new_password_problems(&password, &confirmation);
    drop(confirmation);
    if !problems.is_empty() {
        return Err(Failure::Step(reconstruction::Failure::Password(problems)));
    }
    let hash = reconstruction::derive(request.program, &password, ledger).map_err(Failure::Step)?;
    drop(password);
    Ok(Some(hash))
}

/// Prepares the attempt namespace and publishes the complete intent (D),
/// durable before the commitment: the namespace and attempt directory, the
/// intent published, then the intent, the attempt, the namespace and the
/// root synchronized.
fn prepare_intent(installation: &Installation, intent: &LossRecord) -> Result<(), Failure> {
    let placement = |error: ConversionError| Failure::Step(reconstruction::Failure::Placement(error));
    let namespace = retirement::namespace(&installation.root, true).map_err(placement)?.ok_or(Failure::Retirement(Errno::NOENT))?;
    let attempt = retirement::attempt(&namespace, intent.store, true).map_err(placement)?.ok_or(Failure::Retirement(Errno::NOENT))?;
    #[cfg(test)]
    stop::point(stop::Stop::AfterAttempt)?;
    record::publish(&attempt, intent).map_err(|unpublished| match unpublished {
        record::Unpublished::Uncertain(errno) => Failure::RecordUncertain(errno),
        other => Failure::RecordUnpublished(other),
    })?;
    record::synchronize(&installation.root, &namespace, &attempt).map_err(Failure::RecordUncertain)
}

/// The namespace and attempt directory of a committed attempt.
fn committed_attempt(installation: &Installation, store: Identity) -> Result<(OwnedFd, OwnedFd), Failure> {
    let placement = |error| Failure::Step(reconstruction::Failure::Placement(error));
    let namespace = retirement::namespace(&installation.root, false).map_err(placement)?;
    let attempt = match &namespace {
        Some(namespace) => retirement::attempt(namespace, store, false).map_err(placement)?,
        None => None,
    };
    match (namespace, attempt) {
        (Some(namespace), Some(attempt)) => Ok((namespace, attempt)),
        _ => Err(Failure::LossRecord(record::Defect::Missing)),
    }
}

/// Retires the former authority (F) and establishes the authoritative
/// retirement completion (G): the non-replacing rename of
/// `authentication/` if present, both directories synchronized, then the
/// D09 retirement-completion record of the disposition the retired entry
/// establishes, synchronized.
fn complete_retirement(installation: &Installation, intent: &LossRecord, report: &mut Report) -> Result<(), Failure> {
    let (namespace, attempt) = committed_attempt(installation, intent.store)?;
    #[cfg(test)]
    stop::point(stop::Stop::BeforeRename)?;
    if layout::lookup(&installation.root, DIRECTORY, Object::Directory).map_err(Failure::Storage)?.is_some() {
        match rustix::fs::renameat_with(&installation.root, DIRECTORY, &attempt, DIRECTORY, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(errno) if evidence::rename_definite(errno) => return Err(Failure::Retirement(errno)),
            Err(errno) => return Err(Failure::RetirementUncertain(errno)),
        }
        #[cfg(test)]
        stop::point(stop::Stop::AfterRename)?;
    }
    rustix::fs::fsync(&attempt).map_err(Failure::RetirementUncertain)?;
    rustix::fs::fsync(&installation.root).map_err(Failure::RetirementUncertain)?;
    let retired = layout::lookup(&attempt, DIRECTORY, Object::Directory).map_err(Failure::Storage)?.is_some();
    if retired {
        report.retired = reconstruction::retired_path(installation, intent.store);
    }
    #[cfg(test)]
    stop::point(stop::Stop::BeforeCompletion)?;
    let disposition = if retired { Disposition::Retired } else { Disposition::Absent };
    let record = completion::Completion { installation: intent.installation, former: intent.former, store: intent.store, disposition };
    held_read(|| completion::publish(&attempt, &record))?.map_err(|unpublished| match unpublished {
        completion::Unpublished::Uncertain(errno) => Failure::RecordUncertain(errno),
        other => Failure::CompletionUnpublished(other),
    })?;
    completion::synchronize(&installation.root, &namespace, &attempt).map_err(Failure::RecordUncertain)
}

/// Makes the committed intent, and the retirement-completion record where
/// one is published, durable before a resumption relies on them, and
/// reports the retired entry.
fn rely_on_records(installation: &Installation, phase: &Phase, report: &mut Report) -> Result<(), Failure> {
    let (namespace, attempt) = committed_attempt(installation, phase.store)?;
    record::synchronize(&installation.root, &namespace, &attempt).map_err(Failure::RecordUncertain)?;
    if phase.completion.is_some() {
        completion::synchronize(&installation.root, &namespace, &attempt).map_err(Failure::RecordUncertain)?;
    }
    if phase.retired {
        report.retired = reconstruction::retired_path(installation, phase.store);
    }
    Ok(())
}

/// The operator's replacement (`--replace-lost-pepper`), under the
/// ownership its caller established (see the module documentation).
pub(crate) fn replace(installation: &Installation, mut request: Request<'_>) -> Report {
    let mut report = Report {
        examination: Examination::new(),
        progress: Progress::Unchanged,
        store: None,
        retired: None,
        kept: false,
        closure: None,
        closed: None,
        binding: None,
        enrolled: None,
        database: None,
        failure: None,
    };
    if let Err(failure) = run(installation, &mut request, &mut report) {
        report.failure = Some(failure);
    }
    report
}

/// Enrolls a fresh logical identity for the confirmed database `application`
/// (C′, D11.3) and reports exactly what was written: nothing, the identity
/// (durably; the original authority stays authoritative), or an outcome that
/// is not established, after which nothing proceeds.
fn enroll_identity(database: &Path, application: &Application, custody: &Exclusion<'_>, now: i64, report: &mut Report) -> Result<DatabaseIdentity, Failure> {
    #[cfg(test)]
    stop::point(stop::Stop::BeforeEnrollment)?;
    let proposed = DatabaseIdentity::generate().map_err(Failure::Random)?;
    let failure = match ledger::enroll(database, application, proposed, custody, now) {
        Ok(reopened) => {
            report.progress = Progress::Enrolled;
            report.enrolled = Some(proposed);
            report.examination.application = Some(reopened);
            return Ok(proposed);
        }
        Err(failure) => failure,
    };
    match failure.written {
        Written::Nothing => {}
        Written::Committed => {
            report.progress = Progress::Enrolled;
            report.enrolled = Some(proposed);
        }
        Written::Unknown => {
            report.progress = Progress::EnrollmentUncertain;
            report.enrolled = Some(proposed);
            return Err(Failure::EnrollmentUncertain(failure.error.to_string()));
        }
    }
    Err(match failure.error {
        ledger::EnrollmentError::Database(refusal) => Failure::Application(refusal),
        ledger::EnrollmentError::Generation => Failure::Generation,
        ledger::EnrollmentError::Population => Failure::Population,
        other => Failure::Enrollment(other.to_string()),
    })
}

fn run(installation: &Installation, request: &mut Request<'_>, report: &mut Report) -> Result<(), Failure> {
    let custody = Exclusion(installation);
    // A, B: the assessment repeated under this command's own ownership.
    let (identity, record, condition, phase) = match assess(installation, &mut report.examination)? {
        Assessed::Healthy { .. } => return Err(Failure::Healthy),
        Assessed::Eligible { installation, record, condition } => (installation, record, condition, None),
        Assessed::Resumable { installation, record, phase } => (installation, record, phase.record.condition, Some(phase)),
    };
    let plan = match &phase {
        None => Plan::Retire,
        Some(phase) => plan(phase)?,
    };
    // The committed intent is never changed by renewed confirmations.
    if let Some(phase) = &phase {
        let intent = &phase.record;
        if intent.mode != request.mode || matches!(intent.closure, Closure::Close { .. }) != request.closure.is_some() {
            return Err(Failure::IntentChanged);
        }
        if let Found::Replacement { mode, .. } = &phase.found {
            if *mode != intent.mode {
                return Err(Failure::Ambiguous);
            }
        }
    }
    // C: the reservation in the replacement's allocation holds everything
    // from here on, the authoritative access's working set beside it in the
    // same allocation; the application connection uses the one connection
    // allowance while no authentication connection is open.
    let (ledger_of_replacement, _reservation, octets) = reconstruction::reserve(&request.mode).map_err(Failure::Step)?;
    let _working = ledger_of_replacement
        .reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, ledger::WORKING_BYTES))])
        .map_err(|exhausted| resources(ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }))?;
    let own = phase.as_ref().is_some_and(|phase| own_journal(phase, plan));
    let prepared = match (&phase, &record.evidence) {
        (None, Evidence::Active { store, .. }) => prepared_attempts(installation, identity, *store)?,
        _ => 0,
    };
    report.examination.prepared = prepared;
    let now = (request.now)();
    let application = ledger::examine(request.database, now, &custody, own).map_err(Failure::Application)?;
    report.examination.application = Some(application.clone());
    // A resumption's database must be what the committed intent binds,
    // whatever is confirmed.
    if let Some(phase) = &phase {
        validate_intent(&phase.record, &application)?;
    }
    let (name, store_named) = match &phase {
        None => (condition.name(), None),
        Some(phase) => (RESUMPTION, Some(phase.store)),
    };
    let reference = reference(installation, &record, name, store_named, prepared, request.database, &application);
    report.examination.reference = Some(reference.clone());
    let disabled = request.mode == Mode::Disabled;
    let confirmed = [request.declaration, request.acknowledgement, request.confirmation].iter().all(|value| *value == reference)
        && (request.disabled == Some(reference.as_str())) == disabled
        && (disabled || request.disabled.is_none())
        && request.closure.is_none_or(|value| value == reference);
    if !confirmed {
        return Err(Failure::Reference);
    }
    // This invocation's runtime file identity: every later access of this
    // invocation must reach the same file.
    let runtime = application.id();
    let (former, store, former_binding, closure) = match (&record.evidence, &phase) {
        (Evidence::Active { store: current, .. }, None) => {
            let Application::Settled { population, .. } = &application else {
                return Err(Failure::Application(Refusal::Pending));
            };
            // A fresh attempt never reuses prepared material: its store is
            // new and no attempt directory exists for it.
            let replacement = loop {
                let candidate = Identity::generate().map_err(Failure::Storage)?;
                if candidate != *current && attempt_directory(&installation.root, candidate)?.is_none() {
                    break candidate;
                }
            };
            let closure = match request.closure {
                Some(_) => Closure::Close { population: population.digest, pending: population.pending, closed: population.closed },
                None => Closure::Preserve,
            };
            (*current, replacement, record.binding, closure)
        }
        (Evidence::Replacing { former, store, former_binding, .. }, Some(phase)) => (*former, *store, *former_binding, phase.record.closure),
        _ => return Err(Failure::Evidence),
    };
    report.store = Some(store);
    report.closure = Some(closure);
    if plan == Plan::Retire {
        reconstruction::preflight(installation, store, phase.is_none()).map_err(Failure::Step)?;
    }
    let keep = plan == Plan::Keep;
    let credential = if keep { None } else { prepare_credential(request, &ledger_of_replacement)? };

    // C′ (D11.3): the database's logical identity, enrolled only by a fresh,
    // confirmed attempt whose database holds none; a resumption's is the
    // committed intent's, already required above.
    let intent = match &phase {
        Some(phase) => phase.record.clone(),
        None => {
            let database = match application.identity() {
                IdentityStanding::Established(existing) => existing,
                IdentityStanding::Absent => enroll_identity(request.database, &application, &custody, now, report)?,
            };
            #[cfg(test)]
            stop::point(stop::Stop::AfterEnrollment)?;
            let Application::Settled { generation, .. } = &application else {
                return Err(Failure::Application(Refusal::Pending));
            };
            LossRecord {
                installation: identity,
                former,
                store,
                former_binding,
                condition,
                mode: request.mode.clone(),
                database,
                generation: generation.clone(),
                closure,
            }
        }
    };
    report.database = Some(intent.database);

    // D: the complete intent, durable before the commitment.
    let replacing = Evidence::Replacing { installation: identity, former, store, former_binding };
    if phase.is_none() {
        #[cfg(test)]
        stop::point(stop::Stop::BeforePreparation)?;
        report.progress = Progress::Prepared;
        prepare_intent(installation, &intent)?;
        #[cfg(test)]
        stop::point(stop::Stop::AfterIntent)?;
        // E: the durable irreversible commitment.
        match installation.published(evidence::commit_replacement(&installation.root, &record, &replacing)) {
            Ok(()) => report.progress = Progress::Committed,
            Err(AuthError::Publication(error)) => {
                if matches!(error, PublicationError::Uncertain(_)) {
                    report.progress = Progress::CommitmentUncertain;
                }
                return Err(Failure::Commitment(error));
            }
            Err(error) => return Err(Failure::Storage(error)),
        }
    } else {
        report.progress = Progress::Committed;
    }
    #[cfg(test)]
    stop::point(stop::Stop::AfterCommitment)?;

    // F, G: retirement and its authoritative completion; or, on resumption,
    // the published records made durable before reliance.
    match (&phase, plan) {
        (_, Plan::Retire) => {
            if let Some(phase) = &phase {
                rely_on_records(installation, phase, report)?;
            }
            complete_retirement(installation, &intent, report)?;
        }
        (Some(phase), _) => rely_on_records(installation, phase, report)?,
        (None, _) => return Err(Failure::Evidence),
    }
    report.progress = Progress::Retired;
    #[cfg(test)]
    stop::point(stop::Stop::AfterRetirement)?;

    // H: the separately confirmed closure of exactly the bound population,
    // in one writer session that ends checked and settled; without closure,
    // the database verified unchanged. Both before the replacement can
    // become operational.
    match intent.closure {
        Closure::Close { population, pending, closed } => {
            let bound = ledger::Bound { identity: intent.database, runtime, generation: &intent.generation, population, pending, closed };
            let mut tally = Tally::default();
            let outcome = ledger::close(request.database, &bound, own, &custody, || (request.now)(), &mut tally);
            report.closed = Some(tally);
            outcome.map_err(|error| match error {
                ledger::ClosureError::Population => Failure::Population,
                ledger::ClosureError::Generation => Failure::Generation,
                ledger::ClosureError::Database(refusal) => Failure::Application(refusal),
                ledger::ClosureError::Uncertain(error) => Failure::ClosureUncertain(error.to_string()),
                ledger::ClosureError::Unsettled(refusal) => Failure::Unsettled(refusal.to_string()),
                other => Failure::Closure(other.to_string()),
            })?;
            report.progress = Progress::Closed;
        }
        Closure::Preserve => ledger::verify(request.database, runtime, intent.database, &intent.generation, &custody).map_err(Failure::Application)?,
    }
    #[cfg(test)]
    stop::point(stop::Stop::AfterClosure)?;

    // I: the replacement, kept or established with a fresh pepper.
    let binding = if keep {
        report.kept = true;
        match phase.as_ref().map(|phase| &phase.found) {
            Some(Found::Replacement { binding, .. }) => *binding,
            _ => return Err(Failure::Evidence),
        }
    } else {
        let found = phase.as_ref().filter(|_| plan == Plan::Establish).map(|phase| &phase.found);
        let settlement = |error| Failure::Step(reconstruction::Failure::Settlement(error));
        if found == Some(&Found::IncompleteJournal) {
            reconstruction::settle_journal(installation).map_err(settlement)?;
        }
        if matches!(found, Some(Found::Incomplete | Found::IncompleteJournal)) {
            reconstruction::dispose(installation).map_err(settlement)?;
        }
        // D04: generated only here, after the durable commitment.
        let pepper = super::secrets::pepper().map_err(|error| Failure::Random(error.0))?;
        let session_secret = match intent.mode {
            Mode::Enabled { .. } => Some(super::secrets::session_secret().map_err(|error| Failure::Random(error.0))?),
            Mode::Disabled => None,
        };
        #[cfg(test)]
        stop::point(stop::Stop::AfterPepper)?;
        let binding = Binding::compute(pepper.expose(), identity).ok_or(Failure::Random(Errno::IO))?;
        if former_binding.is_some_and(|former| former.matches(&binding)) {
            return Err(Failure::Random(Errno::IO));
        }
        let authority = Authority {
            installation: identity,
            store,
            retired: false,
            enabled: matches!(intent.mode, Mode::Enabled { .. }),
            operator_username: match &intent.mode {
                Mode::Enabled { username } => Some(username.clone()),
                Mode::Disabled => None,
            },
            password_hash: credential.as_ref().map(|hash| String::from(hash.as_str())),
            session_secret: session_secret.as_ref().map(|secret| String::from(secret.expose())),
            csrf_pepper: String::from(pepper.expose()),
            generation: 1,
        };
        drop(credential);
        if !authority.consistent() || super::initialization::authority_octets(&authority) != octets {
            return Err(Failure::Step(reconstruction::Failure::Establishment(AuthError::InvalidAuthority)));
        }
        reconstruction::establish(installation, &authority, binding).map_err(Failure::Step)?;
        binding
    };
    report.progress = Progress::Established;
    #[cfg(test)]
    stop::point(stop::Stop::AfterEstablishment)?;
    #[cfg(test)]
    stop::point(stop::Stop::BeforeActive)?;

    // K: the one transition that changes the operational binding.
    let active = Evidence::Active { installation: identity, store };
    match installation.published(evidence::complete_replacement(&installation.root, &replacing, &active, binding)) {
        Ok(()) => {
            report.progress = Progress::Active;
            report.binding = Some(binding);
        }
        Err(AuthError::Publication(error)) => {
            if matches!(error, PublicationError::Uncertain(_)) {
                report.progress = Progress::CompletionUncertain;
            }
            return Err(Failure::Completion(error));
        }
        Err(error) => return Err(Failure::Storage(error)),
    }
    #[cfg(test)]
    stop::point(stop::Stop::AfterActive)?;

    // L: the re-examination, within the replacement's reservation.
    installation.limit_opening(Some(octets));
    let standing = installation.standing();
    installation.limit_opening(None);
    match standing.map_err(Failure::Storage)? {
        Standing::Established { installation: i, store: s } if i == identity && s == store => {
            report.progress = Progress::Confirmed;
            Ok(())
        }
        other => Err(Failure::Unconfirmed(other)),
    }
}

/// Whether trusted historical evidence of the installation `identity`,
/// whose operational store is `store`, names `binding` as a former binding
/// a declared loss superseded (NAA-WP7-C-D09). Walks from `store` back
/// through the attempts that produced it: an intent record supplies its
/// former binding and former store (it is read first: a pepper-loss attempt
/// also holds a retirement-completion record), a reconstruction's
/// retirement-completion record alone (which keeps the pepper) its former
/// store; anything else ends the walk. Only committed attempts are on this
/// chain: a prepared, uncommitted intent never produced a store. Bounded by the retirement namespace's entries; nothing is changed;
/// any failure to read identifies nothing.
pub(crate) fn superseded(installation: &Installation, identity: Identity, store: Identity, binding: &Binding) -> bool {
    let Ok(Some(namespace)) = retirement::namespace(&installation.root, false) else {
        return false;
    };
    let Ok(listing) = rustix::fs::Dir::read_from(&namespace) else {
        return false;
    };
    let bound = listing.count();
    let mut current = store;
    for _ in 0..bound {
        let Ok(Some(attempt)) = retirement::attempt(&namespace, current, false) else {
            return false;
        };
        let loss = held_read(|| record::read(&attempt)).ok().and_then(Result::ok).flatten();
        if let Some(loss) = loss {
            if loss.installation != identity || loss.store != current {
                return false;
            }
            if loss.former_binding.is_some_and(|former| former.matches(binding)) {
                return true;
            }
            current = loss.former;
            continue;
        }
        let completion = held_read(|| reconstruction::completion::read(&attempt)).ok().and_then(Result::ok).flatten();
        match completion {
            Some(completion) if completion.installation == identity && completion.store == current => current = completion.former,
            _ => return false,
        }
    }
    false
}

/// Reads the operator's password and confirmation from the controlling
/// terminal: the reconstruction's accepted entry.
pub(crate) fn terminal_entry() -> Result<(CredentialText, CredentialText), terminal::EntryError> {
    reconstruction::terminal_entry()
}

#[cfg(test)]
mod tests;
