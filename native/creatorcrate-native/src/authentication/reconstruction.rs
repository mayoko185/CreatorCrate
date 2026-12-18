//! Emergency authentication reconstruction with the recovered original
//! pepper (NAA-REC-02, NAA-REC-D06 and D07 Option C; NAA-WP7-B-D01 to D08):
//! the work of the operator's offline `--examine-authentication-recovery`
//! and `--reconstruct-authentication`, under the installation ownership their
//! caller established before anything here runs.
//!
//! **Assessment** ([`assess`]) classifies the installation through the one
//! shared classification ([`Installation::standing`]), bounded as the startup
//! examination is (the authority's size learned first with an opening limit
//! of zero, then materialized only within the approved allocation of that
//! size), and reads the trusted lifecycle evidence. Eligible only with
//! version-2 `active` evidence and `AuthorityLost`, a corrupt database, an
//! inconsistent authority, `MismatchedPepper`, `MismatchedStore` or
//! `RetiredStore`; resumable with version-2 `reconstructing` evidence.
//! Everything else is refused, infrastructure failures as what they are,
//! never as damage.
//!
//! **Inspection only before confirmation** (NAA-WP7-B-R1 B1). Examination
//! and the assessment a reconstruction repeats before its confirmations are
//! checked, open every database strictly read-only
//! ([`Installation::inspect_only`]): nothing there rolls back or deletes a
//! rollback journal or writes anything. A hot journal leaves the standing
//! unresolved ([`Failure::Unresolved`]), never established damage: whatever
//! the journal would restore may be healthy. The original authority's
//! journal is never settled by this module (it is retired with its
//! database); the attempt's own never-operational replacement's journal is
//! settled only after the renewed confirmation.
//!
//! **Material** is the operator's export and key file, opened against the
//! trusted evidence's installation identity and binding
//! ([`super::recovery::open`]), never against the export's own fields.
//!
//! **Reference** ([`reference`]): 64 hex digits of SHA-256 over a domain
//! label, the exact trusted evidence record, the classification, the
//! identity and metadata (device, inode, mode, size, modification and change
//! times) of the installation root, the authentication directory, its
//! database and journal, and, for a resumption, the retirement attempt's
//! directory, retired entry, completion record and its publication
//! temporary, and the SHA-256 of the export file. It binds
//! confirmation to that examined state and material; it does not verify the
//! damaged store's contents (a change that leaves every one of those
//! identities and times unchanged is not detected). Nothing secret enters
//! it: the key file is not hashed.
//!
//! **Reconstruction** ([`reconstruct`]), in order, each step only after the
//! previous one succeeded (NAA-WP7-B-D05):
//!
//! - A/B: the caller's ownership; assessment and the material again, the
//!   reference recomputed and required equal to every supplied one;
//! - C: preflight with nothing changed: the replacement's fresh store
//!   identity, the retirement destination and mount placement, the
//!   replacement's allocation and reservation, and, for enabled mode, the
//!   password's terminal entry, validation and derivation;
//! - D: `active{I,S}` replaced by `reconstructing{I, S, S'}`, carrying the
//!   binding: the point of no return;
//! - E: the attempt namespace `authentication-retired/<S'>/`; the whole
//!   `authentication/` directory, if present, renamed without replacement to
//!   `authentication-retired/<S'>/authentication`, both directories
//!   synchronized; then the durable retirement-completion record
//!   ([`completion`], NAA-WP7-B-D09) naming the disposition, `retired` or
//!   `absent`. No replacement is created before that record is durable;
//! - F/G: a new store `{I, S'}` with the exact recovered pepper and fresh
//!   state in the confirmed mode, established in one transaction, closed,
//!   reopened and verified, its pepper agreeing with the binding;
//! - H: `reconstructing` replaced by `active{I,S'}`;
//! - I: the standing re-established as `Established{I,S'}`;
//! - J/K: the caller settles, releases and reports; the operator restarts.
//!
//! **Resumption** is explicit and forward only. Under `reconstructing{I,S,S'}`
//! the phase is derived from authoritative evidence ([`Phase`], [`plan`]):
//! the completion record and the retired entry first. Without a valid record
//! retirement is incomplete: `authentication/`, if present, is the original
//! authority and is retired (never deleted), unless it is positively the
//! attempt's complete replacement `{I,S'}`, which refuses as ambiguous; a
//! retired entry with `authentication/` absent is settled and recorded as
//! `retired`; a retired entry beside an `authentication/` refuses as
//! ambiguous. With a valid record that agrees with the evidence and the
//! retired entry, `authentication/` is the attempt's own (created after the
//! record, never published active): a complete replacement (positively, by
//! its validated identities and binding) is kept, never rebuilt, and
//! published active once its mode and operator match the request; an empty
//! directory, an empty database, or a database whose establishment left a
//! hot journal, is never-operational and is disposed of (the journal settled
//! first) and established again; anything else refuses as ambiguous. A
//! malformed, foreign or contradicted record refuses without mutation.
//!
//! Every secret is held in fixed or cleared storage (the recovered pepper,
//! the material, the terminal entries, the credential request and the
//! derived credential); the stored authority itself, as in every existing
//! opening and provisioning, holds the pepper, hash and session secret in
//! ordinary strings until it is dropped. Complete erasure is not claimed.

pub(crate) mod completion;
pub(crate) mod terminal;

use std::fmt;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustix::fs::{AtFlags, FileType, Mode as FsMode, OFlags, RenameFlags};
use rustix::io::Errno;
use sha2::Digest as _;
use zeroize::Zeroizing;

use super::allocation::{self, Allocation, BODY_UNITS, CONNECTION_BYTES, InstallationFacts, PROCESS_BYTES};
use super::computation::{self, Answer, Job, Step};
use super::conversion::{ConversionError, retirement};
use super::credentials::{self, CredentialText, PasswordProblem, encoded_len};
use super::evidence::{self, Binding, Evidence, Identity, Record};
use super::launch::Program;
use super::layout::{self, DATABASE, DIRECTORY, JOURNAL, RETIRED};
use super::recovery::export::{RECOVERY_BYTES, RECORD_BYTES};
use super::recovery::{self, RecoveredPepper, Refusal as MaterialRefusal, Trusted};
use super::service::{ServiceError, standing_bytes};
use super::store::{self, Authority, Outcome, Pepper, Sizes};
use super::{AuthError, Fence, Installation, Object, PublicationError, Standing, standing_name};
use crate::jobs::resources::{Capacities, Class, Ledger, Need, Reservation, Resource};
use crate::specification::ALLOCATION_OVERHEAD;

/// The reference's domain label.
const REFERENCE_LABEL: &[u8] = b"creatorcrate-authentication-reconstruction-reference-v1";

/// The heap the reference holds beyond the material: the trusted record's
/// encoding and the retirement names and paths it describes.
pub(crate) const REFERENCE_BYTES: u64 = RECORD_BYTES + 4 * (256 + ALLOCATION_OVERHEAD);

/// What the terminal entry and the credential computation's parent hold at
/// most, for the supported credential-input bound `B` (bytes of UTF-8, which
/// is at least as many UTF-16 units): while the confirmation is read, the
/// password's units (at most `2B`), the confirmation's buffer (`B + 1`) and
/// its units (`2B`); afterwards the password's units and the computation's
/// request (`2B` plus its framing), then the derived credential. The larger
/// of those, with their allocations.
pub(crate) const ENTRY_BYTES: u64 = 5 * BODY_UNITS as u64 + 1 + 3 * ALLOCATION_OVERHEAD + 64 + encoded_len() as u64 + ALLOCATION_OVERHEAD;

/// The command's working set besides the connection and the replacement's
/// standing: the material and its opening, the reference and, for enabled
/// mode, the entry.
pub(super) fn working_bytes(enabled: bool) -> u64 {
    RECOVERY_BYTES + REFERENCE_BYTES + if enabled { ENTRY_BYTES } else { 0 }
}

/// The authentication mode the operator explicitly confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Enabled, for the operator's normalized, valid username.
    Enabled { username: String },
    /// Disabled: anyone who reaches the frontend has operator access until
    /// authentication is enabled.
    Disabled,
}

impl Mode {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Mode::Enabled { .. } => "enabled",
            Mode::Disabled => "disabled",
        }
    }

    /// The mode for `--mode <name>`, the enabled mode with the operator's
    /// `username` as supplied (validated and normalized as every username).
    pub(crate) fn parse(name: &str, username: Option<&str>) -> Result<Mode, &'static str> {
        match (name, username) {
            ("enabled", Some(username)) => {
                let input = CredentialText::from_str(username);
                let normalized = credentials::normalize_username(&input);
                credentials::username_string(&normalized)
                    .map(|username| Mode::Enabled { username })
                    .ok_or("the operator username is not valid (1 to 64 of a-z, 0-9, '.', '_', '-', starting and ending with a letter or digit)")
            }
            ("enabled", None) => Err("enabled mode needs --operator-username <name>"),
            ("disabled", None) => Ok(Mode::Disabled),
            ("disabled", Some(_)) => Err("disabled mode takes no operator username"),
            _ => Err("--mode must be enabled or disabled"),
        }
    }
}

/// An eligible condition (NAA-WP7-B-D02), or a resumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
    AuthorityLost,
    Corrupt,
    Inconsistent,
    MismatchedPepper,
    MismatchedStore,
    RetiredStore,
    /// A committed reconstruction that did not complete.
    Interrupted,
}

impl Condition {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Condition::AuthorityLost => "authority-lost",
            Condition::Corrupt => "database-corrupt",
            Condition::Inconsistent => "authority-inconsistent",
            Condition::MismatchedPepper => "mismatched-pepper",
            Condition::MismatchedStore => "mismatched-store",
            Condition::RetiredStore => "retired-store",
            Condition::Interrupted => "interrupted-reconstruction",
        }
    }
}

/// Which material file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    Export,
    Key,
}

/// What `authentication/` holds under `reconstructing` evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Absent,
    /// The complete replacement `{I,S'}`, its mode and operator.
    Replacement { enabled: bool, username: Option<String> },
    /// The attempt's own (a completion record exists): an empty directory,
    /// or an empty database without a journal.
    Incomplete,
    /// The attempt's own: a database whose interrupted establishment left a
    /// hot journal, unsettled.
    IncompleteJournal,
    /// Anything else: without a completion record the original authority,
    /// with one something unidentified.
    Other,
}

/// A resumption's phase, derived from authoritative evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Phase {
    pub(crate) former: Identity,
    pub(crate) store: Identity,
    /// Whether the attempt's directory `authentication-retired/<store>/`
    /// exists.
    pub(crate) attempt: bool,
    /// Whether `authentication-retired/<store>/authentication` exists.
    pub(crate) retired: bool,
    /// The published retirement-completion record's disposition, validated
    /// against the evidence and the retired entry; `None` while retirement
    /// is incomplete.
    pub(crate) completion: Option<completion::Disposition>,
    pub(crate) found: Found,
}

/// What a resumption (or a fresh reconstruction) still has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Complete the retirement (rename the original if present, settle,
    /// publish the record), then establish.
    Retire,
    /// Retirement is complete: establish, disposing of the attempt's own
    /// never-operational replacement first if there is one.
    Establish,
    /// The attempt's complete replacement exists: publish it active.
    Keep,
}

/// What remains, from the phase alone; ambiguity refuses.
pub(crate) fn plan(phase: &Phase) -> Result<Plan, Failure> {
    match (phase.completion, phase.retired, &phase.found) {
        (None, true, Found::Absent) => Ok(Plan::Retire),
        (None, true, _) => Err(Failure::Ambiguous),
        // Never retire the attempt's own replacement as the original.
        (None, false, Found::Replacement { .. }) => Err(Failure::Ambiguous),
        (None, false, _) => Ok(Plan::Retire),
        (Some(_), _, Found::Absent | Found::Incomplete | Found::IncompleteJournal) => Ok(Plan::Establish),
        (Some(_), _, Found::Replacement { .. }) => Ok(Plan::Keep),
        (Some(_), _, Found::Other) => Err(Failure::Ambiguous),
    }
}

/// Why nothing was reconstructed, or why the reconstruction did not
/// complete. Nothing here carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Healthy operational authority: never reconstructed (the healthy
    /// emergency reset is a separate procedure).
    Healthy,
    /// A standing that is not eligible.
    Standing(Standing),
    /// A storage condition that is not established damage: access,
    /// permission, outage, contention, an unsupported schema, damaged
    /// evidence or anything else uncertain.
    Storage(AuthError),
    /// The authority's standing depends on a hot rollback journal that
    /// inspection does not settle: unresolved, never damage.
    Unresolved,
    /// The retirement-completion record, or what stands at its name, is
    /// refused: retirement evidence inconsistent or ambiguous.
    RetirementRecord(completion::Defect),
    /// The retirement-completion record was not published (nothing is at
    /// its name).
    RecordUnpublished(completion::Unpublished),
    /// Whether the retirement-completion record was published, or durably,
    /// is not known.
    RecordUncertain(Errno),
    /// The attempt's own replacement journal could not be settled, or the
    /// settled database was not empty.
    Settlement(AuthError),
    /// Version-1 evidence binds no pepper: nothing can validate an export.
    Version1,
    /// The trusted evidence is not what the classification found.
    Evidence,
    Material { material: Material, errno: Errno },
    Recovery(MaterialRefusal),
    /// The material opened, but not to the operational pepper.
    Different,
    Resources(ServiceError),
    Random(Errno),
    /// A supplied reference differs from the recomputed one.
    Reference,
    /// The resumption's complete replacement has another mode or operator
    /// than the one requested.
    ModeChanged,
    /// Beside the retired entry, `authentication/` holds something that is
    /// not positively the attempt's own.
    Ambiguous,
    /// The authentication directory or the retirement namespace is not on
    /// the root's own mount, or the attempt's directory already exists.
    Placement(ConversionError),
    Password(Vec<PasswordProblem>),
    Entry(terminal::EntryError),
    Computation(computation::Failure),
    Commitment(PublicationError),
    Retirement(Errno),
    /// Whether the rename happened, or durably, is not known.
    RetirementUncertain(Errno),
    Establishment(AuthError),
    Completion(PublicationError),
    /// The re-examination did not establish the replacement.
    Unconfirmed(Standing),
    #[cfg(test)]
    Stopped(stop::Stop),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Healthy => f.write_str("the installation's authentication authority is healthy; it is never reconstructed (a forgotten password is the separate emergency reset)"),
            Failure::Standing(standing) => write!(f, "not eligible for reconstruction: {}", standing_name(standing)),
            Failure::Storage(error) => write!(f, "not established as damage, so never reconstructed: {error}"),
            Failure::Unresolved => f.write_str("the authority's standing depends on a hot rollback journal, which this read-only inspection does not settle; it is not established as damage, so nothing is reconstructed and nothing was changed"),
            Failure::RetirementRecord(defect) => write!(f, "the retirement-completion evidence is inconsistent or ambiguous ({defect:?}); left as it is for the operator"),
            Failure::RecordUnpublished(reason) => write!(f, "the retirement-completion record was not published: {reason:?}"),
            Failure::RecordUncertain(errno) => write!(f, "whether the retirement-completion record was durably published is not known: {errno}"),
            Failure::Settlement(error) => write!(f, "the attempt's own replacement journal was not settled to an empty database: {error}"),
            Failure::Version1 => f.write_str("the lifecycle evidence is version 1 and binds no pepper; nothing can validate a recovery export against it"),
            Failure::Evidence => f.write_str("the trusted lifecycle evidence is not the evidence the examination found"),
            Failure::Material { material, errno } => write!(f, "the {} file cannot be read: {errno}", if *material == Material::Export { "export" } else { "key" }),
            Failure::Recovery(refusal) => write!(f, "the recovery material is refused: {refusal}"),
            Failure::Different => f.write_str("the recovery material opened to a pepper other than the operational one"),
            Failure::Resources(error) => write!(f, "the reconstruction cannot be accommodated: {error:?}"),
            Failure::Random(errno) => write!(f, "the kernel's random source failed: {errno}"),
            Failure::Reference => f.write_str("a supplied reconstruction reference does not match the installation as examined now; examine it again and confirm the new reference"),
            Failure::ModeChanged => f.write_str("the interrupted reconstruction established another mode or operator; it is never silently changed"),
            Failure::Ambiguous => f.write_str("beside the retired authority, authentication/ holds something not positively the attempt's own; left as it is for the operator"),
            Failure::Placement(error) => write!(f, "retirement placement refused: {error}"),
            Failure::Password(problems) => write!(f, "the new password is refused: {problems:?}"),
            Failure::Entry(error) => write!(f, "{error}"),
            Failure::Computation(error) => write!(f, "the credential computation failed: {error:?}"),
            Failure::Commitment(error) => write!(f, "the reconstruction was not committed: {error:?}"),
            Failure::Retirement(errno) => write!(f, "the damaged authority was not retired: {errno}"),
            Failure::RetirementUncertain(errno) => write!(f, "whether the damaged authority was durably retired is not known: {errno}"),
            Failure::Establishment(error) => write!(f, "the replacement authority was not established: {error}"),
            Failure::Completion(error) => write!(f, "the replacement was not published active: {error:?}"),
            Failure::Unconfirmed(standing) => write!(f, "the re-examination found {}", standing_name(standing)),
            #[cfg(test)]
            Failure::Stopped(stop) => write!(f, "interrupted at {stop:?}"),
        }
    }
}

/// How far a reconstruction got: the durable progress the report states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Progress {
    /// Nothing was changed by this invocation.
    Unchanged,
    /// Whether the commitment was published is not known.
    CommitmentUncertain,
    /// `reconstructing` evidence is durable.
    Committed,
    /// The retirement-completion record is durable: the damaged authority
    /// is retired, or there was none to retire.
    Retired,
    /// The replacement store is established and verified.
    Established,
    /// Whether the replacement was published active is not known.
    CompletionUncertain,
    /// `active` evidence names the replacement.
    Active,
    /// The re-examination established the replacement.
    Confirmed,
}

impl Progress {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Progress::Unchanged => "nothing-changed",
            Progress::CommitmentUncertain => "commitment-uncertain",
            Progress::Committed => "committed",
            Progress::Retired => "retired",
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
    /// The classification's name.
    pub(crate) standing: Option<String>,
    pub(crate) version: Option<u8>,
    pub(crate) condition: Option<Condition>,
    pub(crate) phase: Option<Phase>,
    pub(crate) binding: Option<Binding>,
    /// For healthy authority: whether the material recovers exactly the
    /// operational pepper.
    pub(crate) verified: bool,
    /// The material opened against the trusted evidence.
    pub(crate) material: bool,
    pub(crate) reference: Option<String>,
    /// The established store was produced by a completed reconstruction
    /// (its retirement attempt exists).
    pub(crate) reconstructed: bool,
    pub(crate) failure: Option<Failure>,
}

impl Examination {
    fn new() -> Examination {
        Examination {
            installation: None,
            standing: None,
            version: None,
            condition: None,
            phase: None,
            binding: None,
            verified: false,
            material: false,
            reference: None,
            reconstructed: false,
            failure: None,
        }
    }
}

/// The operator's reconstruction request.
pub(crate) struct Request<'a> {
    pub(crate) export: &'a Path,
    pub(crate) key: &'a Path,
    pub(crate) mode: Mode,
    pub(crate) acknowledgement: &'a str,
    pub(crate) confirmation: &'a str,
    /// Required exactly for disabled mode.
    pub(crate) disabled: Option<&'a str>,
    /// Reads the new password and its confirmation (enabled mode only):
    /// the controlling terminal in production.
    pub(crate) entry: &'a mut dyn FnMut() -> Result<(CredentialText, CredentialText), terminal::EntryError>,
    /// The credential computation's program.
    pub(crate) program: &'a Program,
}

/// What a reconstruction established. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) examination: Examination,
    pub(crate) progress: Progress,
    pub(crate) store: Option<Identity>,
    /// The retired damaged authority's path, once retired.
    pub(crate) retired: Option<PathBuf>,
    /// A resumption completed a replacement an earlier attempt established
    /// (its credential is that attempt's).
    pub(crate) kept: bool,
    pub(crate) failure: Option<Failure>,
}

/// Test-only interruption points, armed per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stop {
        BeforeCommitment,
        AfterCommitment,
        /// The attempt's directory exists; nothing renamed.
        AfterAttempt,
        /// Renamed; neither directory synchronized.
        AfterRename,
        /// Retirement settled; no record.
        BeforeRecord,
        /// The record's temporary written; not renamed.
        RecordTemporary,
        /// The record renamed into place, reported uncertain.
        RecordUncertain,
        /// The record durable.
        AfterRetirement,
        AfterStorage,
        AfterEstablishment,
        AfterCompletion,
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

/// What the assessment established, before any material.
enum Assessed {
    Healthy { installation: Identity, store: Identity, record: Record },
    Eligible { installation: Identity, binding: Binding, record: Record, condition: Condition },
    Resumable { installation: Identity, binding: Binding, record: Record, phase: Phase },
}

/// The shared classification, bounded as the startup examination: the
/// authority's size learned with an opening limit of zero within the
/// connection allowance, then the classification within the approved
/// allocation of that size. Nothing of the authority is materialized beyond
/// a reservation.
pub(super) fn classify(installation: &Installation) -> Result<Result<Standing, AuthError>, Failure> {
    let result = (|| {
        let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
        let header = allocation::held(empty, CONNECTION_BYTES).map_err(Failure::Resources)?;
        installation.limit_opening(Some(0));
        let first = installation.standing();
        drop(header);
        let bytes = match first {
            Err(AuthError::Oversized { bytes }) => bytes,
            other => return Ok(other),
        };
        let need = CONNECTION_BYTES
            .checked_add(standing_bytes(bytes))
            .ok_or(Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication }))?;
        let facts = InstallationFacts { sizes: Sizes { authority: bytes, ..Sizes::default() }, installed: 0 };
        let _held = allocation::held(facts, need).map_err(Failure::Resources)?;
        installation.limit_opening(Some(bytes));
        Ok(installation.standing())
    })();
    installation.limit_opening(None);
    result
}

/// The inspection's refusal of a database whose standing depends on its hot
/// journal.
pub(super) const HOT_JOURNAL: AuthError = AuthError::Questionable { object: Object::Journal, defect: layout::Defect::HotJournal };

/// Classifies the installation and reads its trusted evidence (see the module
/// documentation), every database opened strictly read-only.
fn assess(installation: &Installation, report: &mut Examination) -> Result<Assessed, Failure> {
    installation.inspect_only(true);
    let assessed = assess_inspecting(installation, report);
    installation.inspect_only(false);
    assessed
}

fn assess_inspecting(installation: &Installation, report: &mut Examination) -> Result<Assessed, Failure> {
    installation.admissible().map_err(Failure::Storage)?;
    let classified = classify(installation)?;
    report.standing = Some(match &classified {
        Ok(standing) => standing_name(standing).to_owned(),
        Err(AuthError::Corrupt(Object::Database)) => "database corrupt".to_owned(),
        Err(AuthError::Inconsistent) => "authority inconsistent".to_owned(),
        Err(error) if *error == HOT_JOURNAL => "unresolved (hot rollback journal)".to_owned(),
        Err(error) => format!("not established ({error})"),
    });
    let condition = match &classified {
        Ok(Standing::Established { .. }) => None,
        Ok(Standing::AuthorityLost { .. }) => Some(Condition::AuthorityLost),
        Ok(Standing::MismatchedPepper) => Some(Condition::MismatchedPepper),
        Ok(Standing::MismatchedStore) => Some(Condition::MismatchedStore),
        Ok(Standing::RetiredStore) => Some(Condition::RetiredStore),
        Ok(Standing::InterruptedReconstruction) => Some(Condition::Interrupted),
        Ok(other) => return Err(Failure::Standing(other.clone())),
        Err(AuthError::Corrupt(Object::Database)) => Some(Condition::Corrupt),
        Err(AuthError::Inconsistent) => Some(Condition::Inconsistent),
        // Reported once the trusted evidence is read.
        Err(error) if *error == HOT_JOURNAL => None,
        Err(error) => return Err(Failure::Storage(error.clone())),
    };
    let record = match evidence::read_record(&installation.root).map_err(Failure::Storage)? {
        Some((record, _)) => record,
        None => return Err(Failure::Evidence),
    };
    report.installation = Some(record.evidence.installation());
    report.version = Some(if record.binding.is_some() { 2 } else { 1 });
    report.binding = record.binding;
    let Some(binding) = record.binding else {
        return Err(Failure::Version1);
    };
    if matches!(&classified, Err(error) if *error == HOT_JOURNAL) {
        return Err(Failure::Unresolved);
    }
    match (record.evidence.clone(), condition, &classified) {
        (Evidence::Active { installation: i, store: s }, None, Ok(Standing::Established { installation: found, store: held }))
            if i == *found && s == *held =>
        {
            Ok(Assessed::Healthy { installation: i, store: s, record })
        }
        (Evidence::Active { installation: i, .. }, Some(condition), _) if condition != Condition::Interrupted => {
            report.condition = Some(condition);
            Ok(Assessed::Eligible { installation: i, binding, record, condition })
        }
        (Evidence::Reconstructing { installation: i, former, store }, Some(Condition::Interrupted), _) => {
            report.condition = Some(Condition::Interrupted);
            let phase = derive_phase(installation, i, former, store, binding)?;
            report.phase = Some(phase.clone());
            Ok(Assessed::Resumable { installation: i, binding, record, phase })
        }
        _ => Err(Failure::Evidence),
    }
}

/// The retirement attempt's directory for `store`, if it exists.
fn attempt_directory(root: &OwnedFd, store: Identity) -> Result<Option<OwnedFd>, Failure> {
    let Some(namespace) = retirement::namespace(root, false).map_err(Failure::Placement)? else {
        return Ok(None);
    };
    retirement::attempt(&namespace, store, false).map_err(Failure::Placement)
}

/// The resumption's phase under `reconstructing{I, former, store}`, from the
/// completion record first: only a valid record that names this evidence's
/// identities and agrees with the retired entry makes `authentication/` the
/// attempt's own. Inspection only; nothing is synchronized or changed.
fn derive_phase(installation: &Installation, identity: Identity, former: Identity, store: Identity, binding: Binding) -> Result<Phase, Failure> {
    let (attempt, retired, completion) = match attempt_directory(&installation.root, store)? {
        Some(attempt) => {
            let retired = layout::lookup(&attempt, DIRECTORY, Object::Directory).map_err(Failure::Storage)?.is_some();
            // One evidence record's buffer, field table and re-encoding: within
            // the recovery working set's approved term, which nothing else
            // holds before the material is opened.
            let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
            let read = {
                let _held = allocation::held(empty, RECOVERY_BYTES).map_err(Failure::Resources)?;
                completion::read(&attempt)
            };
            let completion = match read.map_err(Failure::RetirementRecord)? {
                None => None,
                Some(record) => {
                    if (record.installation, record.former, record.store) != (identity, former, store) {
                        return Err(Failure::RetirementRecord(completion::Defect::Foreign));
                    }
                    if retired != (record.disposition == completion::Disposition::Retired) {
                        return Err(Failure::RetirementRecord(completion::Defect::Contradicted));
                    }
                    Some(record.disposition)
                }
            };
            (true, retired, completion)
        }
        None => (false, false, None),
    };
    let found = identify(installation, identity, store, binding, completion.is_some())?;
    Ok(Phase { former, store, attempt, retired, completion, found })
}

/// Identifies what `authentication/` holds under `reconstructing` evidence,
/// opening a database only strictly read-only (the caller's inspection).
/// With `attributable` (a valid completion record exists) it is the
/// attempt's own; otherwise it is the original authority, examined only to
/// refuse retiring the attempt's complete replacement as the original, and
/// never opened when a journal is beside it.
fn identify(installation: &Installation, identity: Identity, store: Identity, binding: Binding, attributable: bool) -> Result<Found, Failure> {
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
    let size = |directory: &OwnedFd| {
        layout::lookup(directory, DATABASE, Object::Database).map(|stat| stat.map(|stat| stat.st_size))
    };
    if !contents.journal && size(&directory).map_err(storage)? == Some(0) {
        return Ok(own(Found::Incomplete));
    }
    if contents.journal && !attributable {
        return Ok(Found::Other);
    }
    // Bounded as the classification: the size first, then the opening
    // within the allocation of that size.
    let opened = (|| {
        let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
        let header = allocation::held(empty, CONNECTION_BYTES).map_err(Failure::Resources)?;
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
            .ok_or(Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication }))?;
        let facts = InstallationFacts { sizes: Sizes { authority: bytes, ..Sizes::default() }, installed: 0 };
        let _held = allocation::held(facts, need).map_err(Failure::Resources)?;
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
            if !contents.journal
                && found.installation == identity
                && found.store == store
                && !found.retired
                && evidence::agrees(Some(&binding), &found.csrf_pepper, identity) =>
        {
            Ok(Found::Replacement { enabled: found.enabled, username: found.operator_username.clone() })
        }
        // The attempt's own establishment never committed: its journal is
        // hot (or beside a zero-page file), unsettled until confirmed.
        Err(error) if error == HOT_JOURNAL => Ok(own(Found::IncompleteJournal)),
        Ok(_) | Err(AuthError::Corrupt(_) | AuthError::Inconsistent | AuthError::Questionable { .. }) => Ok(Found::Other),
        Err(error) => Err(storage(error)),
    }
}

/// Reads a material file: a regular file, never through a final symbolic
/// link, at most one byte beyond the format limit, into storage cleared on
/// release.
fn read_material(path: &Path, material: Material) -> Result<Zeroizing<Vec<u8>>, Failure> {
    let failed = |errno| Failure::Material { material, errno };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, FsMode::empty()).map_err(failed)?;
    let stat = rustix::fs::fstat(&fd).map_err(failed)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(failed(Errno::INVAL));
    }
    evidence::read_limited(std::fs::File::from(fd), recovery::LIMIT).map(Zeroizing::new).map_err(failed)
}

/// Opens the material against the trusted installation and binding. Where
/// it is refused for its binding, material that authentically holds a
/// pepper which the installation's trusted loss records, walked back from
/// the operational store `store`, name as declared irrecoverable is refused
/// as `pepper-declared-lost` instead (NAA-WP7-C-D09); anything else keeps
/// its refusal.
fn open_material(installation: &Installation, export: &Path, key: &Path, trusted: Trusted, store: Identity) -> Result<(RecoveredPepper, [u8; 32]), Failure> {
    let export = read_material(export, Material::Export)?;
    let key = read_material(key, Material::Key)?;
    let digest: [u8; 32] = sha2::Sha256::digest(export.as_slice()).into();
    let pepper = match recovery::open(&export, &key, &trusted) {
        Ok(pepper) => pepper,
        Err(MaterialRefusal::IncorrectBinding)
            if recovery::declared_lost(&export, &key, trusted.installation, &|binding| {
                super::pepper_loss::superseded(installation, trusted.installation, store, binding)
            }) =>
        {
            return Err(Failure::Recovery(MaterialRefusal::DeclaredLost));
        }
        Err(refusal) => return Err(Failure::Recovery(refusal)),
    };
    Ok((pepper, digest))
}

/// The store whose pepper the evidence `record` holds operational: the
/// active store, or the former store of a reconstruction.
fn operational_store(record: &Record) -> Option<Identity> {
    match record.evidence {
        Evidence::Active { store, .. } => Some(store),
        Evidence::Reconstructing { former, .. } => Some(former),
        _ => None,
    }
}

/// One object's identity and metadata for the reference.
pub(super) fn describe(hasher: &mut sha2::Sha256, name: &[u8], dir: impl AsFd, entry: &str) {
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name);
    match rustix::fs::statat(dir, entry, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            hasher.update([1]);
            for value in [
                stat.st_dev,
                stat.st_ino,
                u64::from(stat.st_mode),
                stat.st_size as u64,
                stat.st_mtime as u64,
                stat.st_mtime_nsec as u64,
                stat.st_ctime as u64,
                stat.st_ctime_nsec as u64,
            ] {
                hasher.update(value.to_le_bytes());
            }
        }
        Err(Errno::NOENT) => hasher.update([0]),
        Err(errno) => {
            hasher.update([2]);
            hasher.update(errno.raw_os_error().to_le_bytes());
        }
    }
}

/// The reconstruction reference (see the module documentation).
fn reference(installation: &Installation, record: &Record, condition: Condition, export: &[u8; 32], store: Option<Identity>) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(REFERENCE_LABEL);
    let encoded = record.encode();
    hasher.update((encoded.len() as u64).to_le_bytes());
    hasher.update(encoded.as_bytes());
    hasher.update(condition.name().as_bytes());
    describe(&mut hasher, b"root", &installation.root, ".");
    describe(&mut hasher, b"directory", &installation.root, DIRECTORY);
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match rustix::fs::openat(&installation.root, DIRECTORY, flags, FsMode::empty()) {
        Ok(directory) => {
            describe(&mut hasher, b"database", &directory, DATABASE);
            describe(&mut hasher, b"journal", &directory, JOURNAL);
        }
        Err(errno) => hasher.update(errno.raw_os_error().to_le_bytes()),
    }
    if let Some(store) = store {
        let attempt = format!("{RETIRED}/{}", store.hex());
        describe(&mut hasher, b"attempt", &installation.root, &attempt);
        describe(&mut hasher, b"retired", &installation.root, &format!("{attempt}/{DIRECTORY}"));
        describe(&mut hasher, b"completion", &installation.root, &format!("{attempt}/{}", completion::NAME));
        describe(&mut hasher, b"completion-temporary", &installation.root, &format!("{attempt}/{}", completion::TEMPORARY));
    }
    hasher.update(export);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads the operational pepper of the healthy installation within the
/// approved allocation of its authority (the export's accounting) and
/// compares the recovered pepper with it in constant time. The reservation
/// also holds the material.
fn verify_healthy(installation: &Installation, identity: Identity, store_identity: Identity, request: (&Path, &Path), trusted: Trusted) -> Result<bool, Failure> {
    // The established store, opened strictly read-only as the assessment
    // did: its pepper read in place, nothing written.
    let open = |limit: u64| -> Result<(rusqlite::Connection, Authority), Failure> {
        installation.limit_opening(Some(limit));
        let (directory, _) = layout::open_directory(&installation.root).map_err(Failure::Storage)?.ok_or(Failure::Storage(AuthError::Inconsistent))?;
        let contents = layout::contents(&directory).map_err(Failure::Storage)?;
        match installation.open_database(&directory, &contents).map_err(|error| if error == HOT_JOURNAL { Failure::Unresolved } else { Failure::Storage(error) })? {
            (Some(conn), store::Shape::Authentication(authority)) => Ok((conn, authority)),
            (conn, _) => {
                if let Some(conn) = conn {
                    installation.close_checked(conn).map_err(Failure::Storage)?;
                }
                Err(Failure::Storage(AuthError::Inconsistent))
            }
        }
    };
    installation.inspect_only(true);
    let read = (|| {
        let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
        let header = allocation::held(empty, CONNECTION_BYTES).map_err(Failure::Resources)?;
        let authority = match open(0) {
            Err(Failure::Storage(AuthError::Oversized { bytes })) => bytes,
            Ok((conn, _)) => {
                installation.close_checked(conn).map_err(Failure::Storage)?;
                0
            }
            Err(failure) => return Err(failure),
        };
        drop(header);
        let need = CONNECTION_BYTES
            .checked_add(standing_bytes(authority))
            .and_then(|bytes| bytes.checked_add(RECOVERY_BYTES + REFERENCE_BYTES))
            .ok_or(Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication }))?;
        let facts = InstallationFacts { sizes: Sizes { authority, ..Sizes::default() }, installed: 0 };
        let reservation = allocation::held(facts, need).map_err(Failure::Resources)?;
        let (conn, opened) = open(authority)?;
        let pepper = if (opened.installation, opened.store, opened.retired) == (identity, store_identity, false) {
            store::read_pepper(&conn).map_err(Failure::Storage)
        } else {
            Err(Failure::Storage(AuthError::Inconsistent))
        };
        installation.close_checked(conn).map_err(Failure::Storage)?;
        Ok((pepper?, reservation))
    })();
    installation.limit_opening(None);
    installation.inspect_only(false);
    let (pepper, _reservation): (Pepper, _) = read?;
    let (recovered, _) = open_material(installation, request.0, request.1, trusted, store_identity)?;
    Ok(recovered.matches(pepper.as_str()))
}

/// The operator's examination (`--examine-authentication-recovery`): never
/// changes authority or lifecycle evidence.
pub(crate) fn examine(installation: &Installation, export: &Path, key: &Path) -> Examination {
    let mut report = Examination::new();
    if let Err(failure) = examine_into(installation, export, key, &mut report) {
        report.failure = Some(failure);
    }
    report
}

fn examine_into(installation: &Installation, export: &Path, key: &Path, report: &mut Examination) -> Result<(), Failure> {
    match assess(installation, report)? {
        Assessed::Healthy { installation: identity, store, record } => {
            let binding = record.binding.ok_or(Failure::Version1)?;
            report.reconstructed = attempt_directory(&installation.root, store)?.is_some();
            let verified = verify_healthy(installation, identity, store, (export, key), Trusted { installation: identity, binding })?;
            report.material = true;
            report.verified = verified;
            if !verified {
                return Err(Failure::Different);
            }
            Err(Failure::Healthy)
        }
        Assessed::Eligible { installation: identity, binding, record, condition, .. } => {
            let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
            let _held = allocation::held(empty, RECOVERY_BYTES + REFERENCE_BYTES).map_err(Failure::Resources)?;
            let store = operational_store(&record).ok_or(Failure::Evidence)?;
            let (_pepper, digest) = open_material(installation, export, key, Trusted { installation: identity, binding }, store)?;
            report.material = true;
            report.reference = Some(reference(installation, &record, condition, &digest, None));
            Ok(())
        }
        Assessed::Resumable { installation: identity, binding, record, phase } => {
            let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
            let _held = allocation::held(empty, RECOVERY_BYTES + REFERENCE_BYTES).map_err(Failure::Resources)?;
            let store = operational_store(&record).ok_or(Failure::Evidence)?;
            let (_pepper, digest) = open_material(installation, export, key, Trusted { installation: identity, binding }, store)?;
            report.material = true;
            plan(&phase)?;
            report.reference = Some(reference(installation, &record, Condition::Interrupted, &digest, Some(phase.store)));
            Ok(())
        }
    }
}

/// The replacement authority's text as stored: what its allocation is
/// computed from before anything is created.
pub(super) fn replacement_octets(mode: &Mode) -> u64 {
    let zero = Identity::parse(&"0".repeat(32)).expect("32 hex digits");
    let record = Authority {
        installation: zero,
        store: zero,
        retired: false,
        enabled: matches!(mode, Mode::Enabled { .. }),
        operator_username: match mode {
            Mode::Enabled { username } => Some(username.clone()),
            Mode::Disabled => None,
        },
        password_hash: matches!(mode, Mode::Enabled { .. }).then(|| "x".repeat(encoded_len())),
        session_secret: matches!(mode, Mode::Enabled { .. }).then(|| "0".repeat(64)),
        csrf_pepper: "0".repeat(store::PEPPER_LEN),
        generation: 1,
    };
    super::initialization::authority_octets(&record)
}

/// The ledger carrying the replacement authority's approved allocation, and
/// the reconstruction's reservation in it.
pub(super) fn reserve(mode: &Mode) -> Result<(Arc<Ledger>, Reservation, u64), Failure> {
    let octets = replacement_octets(mode);
    let operator = match mode {
        Mode::Enabled { username } => username.len() as u64,
        Mode::Disabled => 0,
    };
    let facts = InstallationFacts { sizes: Sizes { authority: octets, operator, ..Sizes::default() }, installed: 0 };
    let allocation = Allocation::calculate(facts, 1).map_err(Failure::Resources)?;
    let ledger = Arc::new(Ledger::new(allocation.apply(Capacities::new([])), || {}));
    let bytes = CONNECTION_BYTES
        .checked_add(standing_bytes(octets))
        .and_then(|bytes| bytes.checked_add(working_bytes(matches!(mode, Mode::Enabled { .. }))))
        .ok_or(Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication }))?;
    let reservation = ledger
        .reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, bytes))])
        .map_err(|exhausted| Failure::Resources(ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }))?;
    Ok((ledger, reservation, octets))
}

/// Derives the new credential in the accepted isolated computation, its
/// need reserved in the replacement allocation's computation dimension
/// with the per-child process allowance.
pub(super) fn derive(program: &Program, password: &CredentialText, ledger: &Arc<Ledger>) -> Result<Zeroizing<String>, Failure> {
    let units = password.units().unwrap_or(&[]);
    let request = computation::Request::Derive { password: units };
    let need = request.child_need().total().saturating_add(PROCESS_BYTES);
    let _reservation = ledger
        .reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, need))])
        .map_err(|exhausted| Failure::Resources(ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }))?;
    let mut job = Job::start(program, request.encode()).map_err(|error| Failure::Computation(computation::Failure::Launch(error)))?;
    let settled = loop {
        match job.advance() {
            Step::Running => job.wait_ready(Duration::from_millis(200)),
            Step::Settled(settled) => break settled,
        }
    };
    match settled.result {
        Ok(Answer::Derived(hash)) => Ok(hash),
        Ok(_) => Err(Failure::Computation(computation::Failure::Protocol)),
        Err(error) => Err(Failure::Computation(error)),
    }
}

/// The fresh replacement authority's secrets: for enabled mode the entered,
/// validated and derived credential and a fresh session secret.
struct Fresh {
    password_hash: Option<Zeroizing<String>>,
    session_secret: Option<super::secrets::SecretText>,
}

fn prepare_credentials(request: &mut Request<'_>, ledger: &Arc<Ledger>) -> Result<Fresh, Failure> {
    if request.mode == Mode::Disabled {
        return Ok(Fresh { password_hash: None, session_secret: None });
    }
    let (password, confirmation) = (request.entry)().map_err(Failure::Entry)?;
    let problems = credentials::new_password_problems(&password, &confirmation);
    drop(confirmation);
    if !problems.is_empty() {
        return Err(Failure::Password(problems));
    }
    let hash = derive(request.program, &password, ledger)?;
    drop(password);
    let session_secret = super::secrets::session_secret().map_err(|error| Failure::Random(error.0))?;
    Ok(Fresh { password_hash: Some(hash), session_secret: Some(session_secret) })
}

/// The retirement placement: the authentication directory and its entries,
/// and the namespace where it exists, on the root's own mount; the
/// attempt's directory free.
pub(super) fn preflight(installation: &Installation, store: Identity, fresh: bool) -> Result<(), Failure> {
    let misplaced = || Failure::Placement(ConversionError::Primitive { primitive: super::conversion::Primitive::Placement, errno: Errno::XDEV });
    let here = retirement::mount_of(&installation.root, "").map_err(Failure::Placement)?.ok_or_else(misplaced)?;
    if retirement::mount_of(&installation.root, DIRECTORY).map_err(Failure::Placement)?.is_some_and(|mount| mount != here) {
        return Err(misplaced());
    }
    if let Some((directory, _)) = layout::open_directory(&installation.root).map_err(Failure::Storage)? {
        for name in [DATABASE, JOURNAL] {
            if retirement::mount_of(&directory, name).map_err(Failure::Placement)?.is_some_and(|mount| mount != here) {
                return Err(misplaced());
            }
        }
    }
    if let Some(namespace) = retirement::namespace(&installation.root, false).map_err(Failure::Placement)? {
        if retirement::mount_of(&namespace, "").map_err(Failure::Placement)? != Some(here) {
            return Err(misplaced());
        }
        if fresh && layout::lookup(&namespace, &store.hex(), Object::Directory).map_err(Failure::Storage)?.is_some() {
            return Err(Failure::Placement(ConversionError::Primitive { primitive: super::conversion::Primitive::Placement, errno: Errno::EXIST }));
        }
    }
    Ok(())
}

/// The retired entry's path for the report.
pub(super) fn retired_path(installation: &Installation, store: Identity) -> Option<PathBuf> {
    installation.directory_path.parent().map(|root| root.join(RETIRED).join(store.hex()).join(DIRECTORY))
}

/// Completes the attempt's retirement (D09 steps 4 to 6): the attempt
/// namespace; the non-replacing rename of `authentication/` if it is present
/// (the original authority, never deleted, its journal with it); both
/// directories synchronized, which also settles the durability of a rename
/// an earlier invocation made; then the completion record of the
/// disposition the retired entry establishes. Nothing here creates a
/// replacement.
fn complete_retirement(installation: &Installation, identity: Identity, former: Identity, store: Identity, report: &mut Report) -> Result<(), Failure> {
    let namespace = retirement::namespace(&installation.root, true).map_err(Failure::Placement)?.expect("created");
    let attempt = retirement::attempt(&namespace, store, true).map_err(Failure::Placement)?.expect("created");
    #[cfg(test)]
    stop::point(stop::Stop::AfterAttempt)?;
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
        report.retired = retired_path(installation, store);
    }
    #[cfg(test)]
    stop::point(stop::Stop::BeforeRecord)?;
    let disposition = if retired { completion::Disposition::Retired } else { completion::Disposition::Absent };
    let record = completion::Completion { installation: identity, former, store, disposition };
    completion::publish(&attempt, &record).map_err(|unpublished| match unpublished {
        completion::Unpublished::Uncertain(errno) => Failure::RecordUncertain(errno),
        other => Failure::RecordUnpublished(other),
    })
}

/// Makes the published completion record durable before a resumption relies
/// on it, and reports the retired entry.
fn rely_on_retirement(installation: &Installation, phase: &Phase, report: &mut Report) -> Result<(), Failure> {
    let namespace = retirement::namespace(&installation.root, false).map_err(Failure::Placement)?;
    let attempt = match &namespace {
        Some(namespace) => retirement::attempt(namespace, phase.store, false).map_err(Failure::Placement)?,
        None => None,
    };
    let (Some(namespace), Some(attempt)) = (namespace, attempt) else {
        return Err(Failure::RetirementRecord(completion::Defect::Access(Errno::NOENT)));
    };
    completion::synchronize(&installation.root, &namespace, &attempt).map_err(Failure::RecordUncertain)?;
    if phase.retired {
        report.retired = retired_path(installation, phase.store);
    }
    Ok(())
}

/// Establishes and verifies the replacement store (F, G).
pub(super) fn establish(installation: &Installation, record: &Authority, binding: Binding) -> Result<(), Failure> {
    let failed = Failure::Establishment;
    let directory = installation.create_storage().map_err(failed)?;
    #[cfg(test)]
    stop::point(stop::Stop::AfterStorage)?;
    let mut conn = store::connect(&installation.directory_path.join(DATABASE), installation.interruption.borrow().as_ref()).map_err(failed)?;
    match store::establish(&mut conn, record) {
        Outcome::Committed(()) => installation.close_checked(conn).map_err(failed)?,
        Outcome::RolledBack(error) => {
            installation.close_checked(conn).map_err(failed)?;
            return Err(failed(error));
        }
        Outcome::Uncertain(_) => {
            installation.fence(Fence::Commit);
            installation.close_checked(conn).map_err(failed)?;
            return Err(failed(AuthError::UncertainCommit));
        }
    }
    let contents = layout::contents(&directory).map_err(failed)?;
    let (conn, shape) = installation.open_database(&directory, &contents).map_err(failed)?;
    let verified = matches!(&shape, store::Shape::Authentication(found)
        if found == record && evidence::agrees(Some(&binding), &found.csrf_pepper, record.installation));
    if let Some(conn) = conn {
        installation.close_checked(conn).map_err(failed)?;
    }
    if !verified {
        return Err(failed(AuthError::Inconsistent));
    }
    Ok(())
}

/// The operator's reconstruction (`--reconstruct-authentication`), under the
/// ownership its caller established (see the module documentation).
pub(crate) fn reconstruct(installation: &Installation, mut request: Request<'_>) -> Report {
    let mut report = Report {
        examination: Examination::new(),
        progress: Progress::Unchanged,
        store: None,
        retired: None,
        kept: false,
        failure: None,
    };
    if let Err(failure) = run(installation, &mut request, &mut report) {
        report.failure = Some(failure);
    }
    report
}

fn run(installation: &Installation, request: &mut Request<'_>, report: &mut Report) -> Result<(), Failure> {
    // A, B: the assessment repeated under this command's own ownership.
    let assessed = assess(installation, &mut report.examination)?;
    let (identity, binding, record, condition, phase) = match assessed {
        Assessed::Healthy { installation: _, store, .. } => {
            report.examination.reconstructed = attempt_directory(&installation.root, store)?.is_some();
            return Err(Failure::Healthy);
        }
        Assessed::Eligible { installation, binding, record, condition, .. } => (installation, binding, record, condition, None),
        Assessed::Resumable { installation, binding, record, phase } => (installation, binding, record, Condition::Interrupted, Some(phase)),
    };
    // What remains follows from the phase alone; ambiguity refuses here,
    // before anything is prepared.
    let plan = match &phase {
        None => Plan::Retire,
        Some(phase) => plan(phase)?,
    };
    if let Some(phase) = &phase {
        if let Found::Replacement { enabled, username } = &phase.found {
            let same = match &request.mode {
                Mode::Enabled { username: requested } => *enabled && username.as_deref() == Some(requested.as_str()),
                Mode::Disabled => !*enabled && username.is_none(),
            };
            if !same {
                return Err(Failure::ModeChanged);
            }
        }
    }
    // C: the reservation in the replacement's allocation holds everything
    // from here on: the material, the reference and the entry.
    let (ledger, _reservation, octets) = reserve(&request.mode)?;
    let store = operational_store(&record).ok_or(Failure::Evidence)?;
    let (pepper, digest) = open_material(installation, request.export, request.key, Trusted { installation: identity, binding }, store)?;
    report.examination.material = true;
    let reference = reference(installation, &record, condition, &digest, phase.as_ref().map(|phase| phase.store));
    report.examination.reference = Some(reference.clone());
    let supplied = [Some(request.acknowledgement), Some(request.confirmation), request.disabled];
    let disabled_needed = request.mode == Mode::Disabled;
    if supplied[..2].iter().any(|value| *value != Some(reference.as_str()))
        || (disabled_needed && request.disabled != Some(reference.as_str()))
        || (!disabled_needed && request.disabled.is_some())
    {
        return Err(Failure::Reference);
    }

    let (former, store) = match (&record.evidence, &phase) {
        (Evidence::Active { store, .. }, None) => {
            let replacement = loop {
                let candidate = Identity::generate().map_err(Failure::Storage)?;
                if candidate != *store {
                    break candidate;
                }
            };
            (*store, replacement)
        }
        (Evidence::Reconstructing { former, store, .. }, Some(_)) => (*former, *store),
        _ => return Err(Failure::Evidence),
    };
    report.store = Some(store);
    let keep = plan == Plan::Keep;
    if plan == Plan::Retire {
        preflight(installation, store, phase.is_none())?;
    }
    let fresh = if keep { Fresh { password_hash: None, session_secret: None } } else { prepare_credentials(request, &ledger)? };
    #[cfg(test)]
    stop::point(stop::Stop::BeforeCommitment)?;

    // D: the commitment.
    let reconstructing = Evidence::Reconstructing { installation: identity, former, store };
    if phase.is_none() {
        let active = Evidence::Active { installation: identity, store: former };
        match installation.published(evidence::reconstruct(&installation.root, &active, &reconstructing, binding)) {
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

    // E: retirement completed and recorded durably before any replacement;
    // or, on resumption, the published record made durable before reliance.
    match (&phase, plan) {
        (_, Plan::Retire) => complete_retirement(installation, identity, former, store, report)?,
        (Some(phase), _) => rely_on_retirement(installation, phase, report)?,
        (None, _) => return Err(Failure::Evidence),
    }
    report.progress = Progress::Retired;
    #[cfg(test)]
    stop::point(stop::Stop::AfterRetirement)?;

    if keep {
        report.kept = true;
    } else {
        // The attempt's own never-operational replacement (attributable only
        // through the completion record): its journal settled now, after the
        // renewed confirmation, then removed before establishment.
        let found = phase.as_ref().filter(|_| plan == Plan::Establish).map(|phase| &phase.found);
        if found == Some(&Found::IncompleteJournal) {
            settle_journal(installation).map_err(Failure::Settlement)?;
        }
        if matches!(found, Some(Found::Incomplete | Found::IncompleteJournal)) {
            dispose(installation).map_err(Failure::Settlement)?;
        }
        let record = Authority {
            installation: identity,
            store,
            retired: false,
            enabled: matches!(request.mode, Mode::Enabled { .. }),
            operator_username: match &request.mode {
                Mode::Enabled { username } => Some(username.clone()),
                Mode::Disabled => None,
            },
            password_hash: fresh.password_hash.as_ref().map(|hash| String::from(hash.as_str())),
            session_secret: fresh.session_secret.as_ref().map(|secret| String::from(secret.expose())),
            csrf_pepper: String::from(pepper.as_str()),
            generation: 1,
        };
        drop(fresh);
        if !record.consistent() || super::initialization::authority_octets(&record) != octets {
            return Err(Failure::Establishment(AuthError::InvalidAuthority));
        }
        establish(installation, &record, binding)?;
    }
    drop(pepper);
    report.progress = Progress::Established;
    #[cfg(test)]
    stop::point(stop::Stop::AfterEstablishment)?;

    // H: completion.
    let active = Evidence::Active { installation: identity, store };
    match installation.published(evidence::reconstruct(&installation.root, &reconstructing, &active, binding)) {
        Ok(()) => report.progress = Progress::Active,
        Err(AuthError::Publication(error)) => {
            if matches!(error, PublicationError::Uncertain(_)) {
                report.progress = Progress::CompletionUncertain;
            }
            return Err(Failure::Completion(error));
        }
        Err(error) => return Err(Failure::Storage(error)),
    }
    #[cfg(test)]
    stop::point(stop::Stop::AfterCompletion)?;

    // I: the re-examination, within the replacement's reservation.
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

/// Settles the hot journal of the attempt's own never-operational
/// replacement, after the renewed confirmation: the ordinary read/write
/// opening rolls it back (or, beside a zero-page file, discards it), and the
/// connection is closed checked. [`dispose`] then requires the empty
/// database the establishment began from.
pub(super) fn settle_journal(installation: &Installation) -> Result<(), AuthError> {
    let conn = store::connect(&installation.directory_path.join(DATABASE), installation.interruption.borrow().as_ref())?;
    installation.close_checked(conn)
}

/// Removes the attempt's own incomplete replacement: an empty
/// `authentication/` or one holding only an empty database without a
/// journal; anything else is left and refused.
pub(super) fn dispose(installation: &Installation) -> Result<(), AuthError> {
    let Some((directory, _)) = layout::open_directory(&installation.root)? else {
        return Ok(());
    };
    let contents = layout::contents(&directory)?;
    let empty = contents.database.is_none()
        || (!contents.journal && layout::lookup(&directory, DATABASE, Object::Database)?.is_some_and(|stat| stat.st_size == 0));
    if !empty {
        return Err(AuthError::Inconsistent);
    }
    let removal = |errno| AuthError::Access { object: Object::Directory, errno };
    for name in [JOURNAL, DATABASE] {
        match rustix::fs::unlinkat(&directory, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(removal(errno)),
        }
    }
    rustix::fs::fsync(&directory).map_err(removal)?;
    drop(directory);
    rustix::fs::unlinkat(&installation.root, DIRECTORY, AtFlags::REMOVEDIR).map_err(removal)?;
    rustix::fs::fsync(&installation.root).map_err(removal)?;
    Ok(())
}

/// Reads the new password and its confirmation from the controlling
/// terminal (enabled mode): UTF-8 entries converted to UTF-16 units for the
/// existing password rules. Invalid UTF-8 is refused as unreadable.
pub(crate) fn terminal_entry() -> Result<(CredentialText, CredentialText), terminal::EntryError> {
    let terminal = terminal::Terminal::open()?;
    terminal.say("The new operator password is read from this terminal without echo.\n")?;
    let read = |prompt: &str| -> Result<CredentialText, terminal::EntryError> {
        let entry = terminal.entry(prompt, BODY_UNITS)?;
        let text = std::str::from_utf8(&entry).map_err(|_| terminal::EntryError::Io(Errno::ILSEQ))?;
        let count = text.encode_utf16().count();
        let mut units = Zeroizing::new(Vec::with_capacity(count));
        units.extend(text.encode_utf16());
        Ok(CredentialText::Text(units))
    };
    let password = read("New operator password: ")?;
    let confirmation = read("Confirm the new operator password: ")?;
    Ok((password, confirmation))
}

#[cfg(test)]
pub(super) mod tests;
