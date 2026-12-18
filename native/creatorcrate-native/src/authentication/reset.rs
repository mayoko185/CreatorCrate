//! The healthy-authority emergency credential reset (NAA-REC-02 as amended
//! by NAA-WP7-B2-D01 to D06): the work of the operator's offline
//! `--examine-authentication-reset` and `--reset-authentication-credentials`,
//! under the installation ownership their caller established before anything
//! here runs.
//!
//! **Outcome.** The operator's password in an otherwise healthy, enabled
//! authority is replaced; a fresh session-signing secret replaces the old one,
//! the generation advances once and every session is deleted, in one
//! transaction. Authentication stays enabled at every point. The operator
//! username, installation identity, store incarnation, pepper, lifecycle
//! evidence and everything derived from them are untouched, so recovery
//! exports and username-derived creation ownership stay valid. Nothing is
//! reconstructed, disabled, replaced or restarted.
//!
//! **Examination** ([`examine`]) and the examination a reset repeats before
//! its confirmations are checked open every database strictly read-only
//! ([`Installation::inspect_only`], the WP7-B inspection): a hot rollback
//! journal is never settled and leaves the standing unresolved. Bounded as the
//! startup examination: the authority's size is learned with an opening limit
//! of zero within the connection allowance, then the authority is opened
//! within the allocation of that size. Eligible only for `Established`
//! authority (version-1 or version-2 `active` evidence naming the store,
//! identities, schema, consistency and the version-2 binding validated by the
//! shared opening) that is enabled with an operator; everything else is
//! refused under its own classification, infrastructure failures as what they
//! are.
//!
//! **Reference** ([`reference`]): 64 hex digits of SHA-256 over a domain label
//! and, length-prefixed, the exact trusted lifecycle record, the installation
//! and store identities, the generation and the operator username. Nothing
//! secret enters it. It is confirmation context, not a credential: every
//! authority mutation advances the generation, so it goes stale.
//!
//! **Reset** ([`reset`]), each step only after the previous succeeded: the
//! examination repeated and both supplied references required equal to the
//! recomputed one; the reservation; the new password and its confirmation from
//! the caller's entry (the controlling terminal in production), validated by
//! the existing rules; derivation in the accepted isolated computation child;
//! a fresh session secret; the ordinary validated opening, its authority
//! required to be the examined one; the expected after-state prepared; one
//! transaction that rechecks the expected before-state and writes through the
//! existing authority write; checked closure; verification by a checked
//! reopening.
//!
//! **Uncertainty.** An uncertain commitment fences the store and the
//! installation. Only after the original connection's checked closure, the
//! ordinary validated opening reopens the store and the complete state is
//! observed against both prepared states: applied, not applied or
//! unresolved. Nothing is replayed, compensated or rolled back.
//!
//! The entries, the credential request, the derived hash, the fresh secret
//! and the expected states are held in cleared storage where this module
//! controls them; the stored authority, as in every opening, holds its text in
//! ordinary strings until dropped. Complete erasure is not claimed.

use std::fmt;
use std::sync::Arc;

use sha2::Digest as _;
use zeroize::Zeroize as _;

use super::allocation::{self, Allocation, CONNECTION_BYTES, InstallationFacts};
use super::computation;
use super::credentials::{self, CredentialText, PasswordProblem, encoded_len};
use super::evidence::{self, Binding, Evidence, Identity, Record};
use super::launch::Program;
use super::reconstruction::{self, terminal};
use super::recovery::export::RECORD_BYTES;
use super::secrets::{self, SECRET_BYTES};
use super::service::{ServiceError, standing_bytes, write_authority};
use super::store::{self, Authority, Outcome, Sizes};
use super::{AuthError, AuthenticationStore, Installation, Object, Standing, standing_name};
use crate::jobs::resources::{Capacities, Class, Ledger, Need, Reservation, Resource};
use crate::specification::ALLOCATION_OVERHEAD;

/// The reference's domain label.
const REFERENCE_LABEL: &[u8] = b"creatorcrate-authentication-reset-reference-v1";

/// What the examination holds beyond the connection, the materialized
/// authority's standing copies and the retained facts: the trusted record as
/// read and its decoded field table, its canonical encoding, the hashing
/// state and the hexadecimal texts it reports (identities, binding,
/// reference).
pub(crate) const REFERENCE_BYTES: u64 = 3 * RECORD_BYTES + 8 * (128 + ALLOCATION_OVERHEAD);

/// The fresh session secret as generated and as stored in the expected
/// after-state.
const SECRET_TEXT_BYTES: u64 = 2 * (2 * SECRET_BYTES as u64 + ALLOCATION_OVERHEAD);

/// One Rust copy of an authority of `authority` materialized bytes: its text
/// and one allocation for each of its six text fields.
fn authority_copy(authority: u64) -> u64 {
    authority.saturating_add(6 * ALLOCATION_OVERHEAD + std::mem::size_of::<Authority>() as u64)
}

/// What the reset holds beyond the connection, the authority's standing
/// copies and the terminal entry: the examined facts and reference, the fresh
/// secret and three authority copies, the expected before and after states
/// and the observation that verifies or reconciles the transition.
fn state_bytes(authority: u64) -> u64 {
    authority_copy(authority)
        .saturating_mul(3)
        .saturating_add(authority_copy(authority))
        .saturating_add(REFERENCE_BYTES)
        .saturating_add(SECRET_TEXT_BYTES)
}

/// Why nothing was reset, or why a reset did not establish its outcome.
/// Nothing here carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Healthy authority with authentication disabled: no credential is
    /// inaccessible.
    Disabled,
    /// Another standing.
    Standing(Standing),
    /// Damaged authority (a corrupt database or an inconsistent authority).
    Damaged(AuthError),
    /// The standing depends on a hot rollback journal that read-only
    /// inspection does not settle: unresolved, never damage.
    Unresolved,
    /// A storage condition that is not established damage: access,
    /// permission, outage, contention, an unsupported schema, damaged
    /// evidence or anything else uncertain.
    Storage(AuthError),
    /// The trusted lifecycle evidence is not what the classification found.
    Evidence,
    Resources(ServiceError),
    /// A supplied reference differs from the recomputed one.
    Reference,
    /// The generation cannot advance.
    Exhausted,
    Password(Vec<PasswordProblem>),
    Entry(terminal::EntryError),
    Computation(computation::Failure),
    Random(rustix::io::Errno),
    /// The authority is no longer the examined one (before or inside the
    /// transaction): nothing was written.
    Superseded,
    /// The transaction was rolled back, confirmed.
    RolledBack(AuthError),
    /// The transaction's outcome was uncertain; the checked reopening
    /// established that it was not applied.
    NotApplied,
    /// Whether the transaction applied is not established.
    Uncertain,
    /// The transaction committed, but the checked reopening did not observe
    /// the expected result.
    Unverified,
    #[cfg(test)]
    Stopped(stop::Stop),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Disabled => f.write_str("authentication is disabled: no operator credential is inaccessible, so nothing is reset"),
            Failure::Standing(standing) => write!(f, "not eligible for an emergency credential reset: {}", standing_name(standing)),
            Failure::Damaged(error) => write!(f, "the authentication authority is damaged ({error}); it is never reset"),
            Failure::Unresolved => f.write_str("the authority's standing depends on a hot rollback journal, which this read-only examination does not settle; nothing was changed"),
            Failure::Storage(error) => write!(f, "the authentication authority is not established as healthy, so nothing is reset: {error}"),
            Failure::Evidence => f.write_str("the trusted lifecycle evidence is not the evidence the examination found"),
            Failure::Resources(error) => write!(f, "the reset cannot be accommodated: {error:?}"),
            Failure::Reference => f.write_str("a supplied reset reference does not match the installation as examined now; examine it again and confirm the new reference"),
            Failure::Exhausted => f.write_str("the authentication generation cannot advance; nothing was changed"),
            Failure::Password(problems) => write!(f, "the new password is refused: {problems:?}"),
            Failure::Entry(error) => write!(f, "{error}"),
            Failure::Computation(error) => write!(f, "the credential computation failed: {error:?}"),
            Failure::Random(errno) => write!(f, "the kernel's random source failed: {errno}"),
            Failure::Superseded => f.write_str("the authentication authority changed after it was examined; nothing was written"),
            Failure::RolledBack(error) => write!(f, "the reset transaction was rolled back: {error}"),
            Failure::NotApplied => f.write_str("the reset transaction's outcome was uncertain; reopening established that it was not applied"),
            Failure::Uncertain => f.write_str("whether the reset transaction applied could not be established"),
            Failure::Unverified => f.write_str("the reset transaction committed, but reopening did not observe the expected result"),
            #[cfg(test)]
            Failure::Stopped(stop) => write!(f, "interrupted at {stop:?}"),
        }
    }
}

impl Failure {
    /// The refusal's class, as the report names it.
    pub(crate) fn class(&self) -> &'static str {
        match self {
            Failure::Disabled => "authentication-disabled",
            Failure::Standing(Standing::InterruptedReconstruction) => "interrupted-reconstruction",
            Failure::Standing(Standing::InterruptedPepperReplacement) => "interrupted-pepper-replacement",
            Failure::Standing(Standing::AuthorityLost { .. } | Standing::MismatchedPepper | Standing::MismatchedStore | Standing::RetiredStore)
            | Failure::Damaged(_) => "damaged-authority",
            Failure::Standing(Standing::Unconverted | Standing::UnexaminedLegacy) => "legacy-unconverted",
            Failure::Standing(_) => "not-established",
            Failure::Unresolved => "unresolved-journal",
            Failure::Storage(AuthError::UnsupportedSchema) => "unsupported-schema",
            Failure::Storage(AuthError::Evidence(_)) | Failure::Evidence => "damaged-evidence",
            Failure::Storage(_) | Failure::Resources(_) | Failure::Random(_) => "unavailable",
            Failure::Reference => "stale-reference",
            Failure::Exhausted => "generation-exhausted",
            Failure::Password(_) => "invalid-password",
            Failure::Entry(terminal::EntryError::NoTerminal(_)) => "no-terminal",
            Failure::Entry(_) => "entry-cancelled",
            Failure::Computation(_) => "computation-failed",
            Failure::Superseded => "superseded",
            Failure::RolledBack(_) => "rolled-back",
            Failure::NotApplied => "not-applied",
            Failure::Uncertain => "uncertain",
            Failure::Unverified => "unverified",
            #[cfg(test)]
            Failure::Stopped(_) => "stopped",
        }
    }

    /// What the operator does next.
    pub(crate) fn next(&self) -> &'static str {
        match self.class() {
            "authentication-disabled" => "nothing is inaccessible: start the deployment and enable authentication in Settings -> Security",
            "damaged-authority" | "interrupted-reconstruction" => {
                "the authority is damaged or an emergency reconstruction is interrupted: use --examine-authentication-recovery"
            }
            "interrupted-pepper-replacement" => {
                "an irrecoverable-pepper replacement is committed and incomplete: examine it with --examine-pepper-loss and resume it with --replace-lost-pepper"
            }
            "legacy-unconverted" => "the installation's outgoing authority is not converted: convert it with --convert-installation",
            "unresolved-journal" => "the authority depends on a hot rollback journal: an ordinary validated startup settles it; examine again afterwards",
            "unsupported-schema" => "the authentication schema is newer than this build: use the build that wrote it",
            "damaged-evidence" | "not-established" => "the installation is not established healthy authority: investigate its lifecycle evidence and storage",
            "stale-reference" => "examine the installation again and confirm with its new reference",
            "invalid-password" | "entry-cancelled" | "no-terminal" | "computation-failed" | "generation-exhausted" | "superseded" | "rolled-back" | "not-applied" => {
                "the previous credentials stay in force; examine again before another reset"
            }
            "uncertain" | "unverified" => "do not repeat the reset blindly: examine the installation again to establish its generation and credentials",
            _ => "resolve the reported condition and examine again; nothing authorizes a reset meanwhile",
        }
    }
}

/// The trusted facts of eligible authority. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Examined {
    pub(crate) installation: Identity,
    pub(crate) store: Identity,
    pub(crate) generation: i64,
    pub(crate) username: String,
    /// The examined authority's stored sizes and encoding.
    pub(crate) sizes: Sizes,
    pub(crate) reference: String,
}

/// What an examination established. Nothing here is secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Examination {
    /// The classification's name.
    pub(crate) standing: Option<String>,
    pub(crate) installation: Option<Identity>,
    pub(crate) store: Option<Identity>,
    pub(crate) version: Option<u8>,
    pub(crate) binding: Option<Binding>,
    pub(crate) generation: Option<i64>,
    pub(crate) username: Option<String>,
    /// The stored sessions the reset would invalidate.
    pub(crate) sessions: Option<i64>,
    /// Present exactly when eligible.
    pub(crate) reference: Option<String>,
    pub(crate) failure: Option<Failure>,
}

/// The operator's reset request.
pub(crate) struct Request<'a> {
    pub(crate) acknowledgement: &'a str,
    pub(crate) confirmation: &'a str,
    /// Reads the new password and its confirmation: the controlling terminal
    /// in production.
    pub(crate) entry: &'a mut dyn FnMut() -> Result<(CredentialText, CredentialText), terminal::EntryError>,
    /// The credential computation's program.
    pub(crate) program: &'a Program,
}

/// What became of the authoritative transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    /// No transaction was attempted.
    None,
    /// Rolled back, confirmed.
    RolledBack,
    /// The transaction found another authority and wrote nothing.
    Superseded,
    /// Observed applied by a checked reopening.
    Applied,
    /// Observed not applied by a checked reopening.
    NotApplied,
    /// Neither established.
    Unresolved,
}

impl Transition {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Transition::None => "none",
            Transition::RolledBack => "rolled-back",
            Transition::Superseded => "superseded",
            Transition::Applied => "applied",
            Transition::NotApplied => "not-applied",
            Transition::Unresolved => "unresolved",
        }
    }
}

/// What a reset established. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) examination: Examination,
    pub(crate) transition: Transition,
    /// The generation the transition establishes, once prepared.
    pub(crate) generation_after: Option<i64>,
    /// The sessions the transaction deleted, once counted inside it.
    pub(crate) sessions_invalidated: Option<i64>,
    pub(crate) failure: Option<Failure>,
}

/// Test-only interruption points, armed per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stop {
        /// Everything prepared; the store not yet opened for writing.
        BeforeTransaction,
        /// The checked reopening that verifies or reconciles is unavailable.
        Reopening,
    }

    thread_local! {
        static ARMED: Cell<Option<Stop>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(stop: Stop) {
        ARMED.with(|armed| armed.set(Some(stop)));
    }

    pub(super) fn hit(stop: Stop) -> bool {
        if ARMED.with(Cell::get) == Some(stop) {
            ARMED.with(|armed| armed.set(None));
            return true;
        }
        false
    }
}

/// The inspection's refusal of a database whose standing depends on its hot
/// journal.
const HOT_JOURNAL: AuthError = AuthError::Questionable { object: Object::Journal, defect: super::layout::Defect::HotJournal };

/// A storage failure as the reset classifies it.
fn storage(error: AuthError) -> Failure {
    match error {
        error if error == HOT_JOURNAL => Failure::Unresolved,
        AuthError::Corrupt(Object::Database) | AuthError::Inconsistent => Failure::Damaged(error),
        AuthError::NotAdmitted(standing) => Failure::Standing(standing),
        error => Failure::Storage(error),
    }
}

/// Clears the secret text of `authority` in place.
fn scrub(authority: &mut Authority) {
    for text in [&mut authority.password_hash, &mut authority.session_secret] {
        if let Some(text) = text {
            text.zeroize();
        }
    }
    authority.csrf_pepper.zeroize();
}

/// Whether two secret texts are equal, compared in constant time.
fn secret_equal(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.len() == b.len() && ctutils::CtEq::ct_eq(a.as_bytes(), b.as_bytes()).to_bool(),
        (None, None) => true,
        _ => false,
    }
}

/// Whether `a` is exactly `b`, every secret field compared in constant time.
fn same(a: &Authority, b: &Authority) -> bool {
    let hash = secret_equal(a.password_hash.as_deref(), b.password_hash.as_deref());
    let secret = secret_equal(a.session_secret.as_deref(), b.session_secret.as_deref());
    let pepper = secret_equal(Some(&a.csrf_pepper), Some(&b.csrf_pepper));
    hash & secret
        & pepper
        & (a.installation == b.installation
            && a.store == b.store
            && a.retired == b.retired
            && a.enabled == b.enabled
            && a.operator_username == b.operator_username
            && a.generation == b.generation)
}

/// The reset reference (see the module documentation).
pub(crate) fn reference(record: &Record, installation: Identity, store: Identity, generation: i64, username: &str) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(REFERENCE_LABEL);
    let mut field = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(record.encode().as_bytes());
    field(installation.hex().as_bytes());
    field(store.hex().as_bytes());
    field(&generation.to_le_bytes());
    field(username.as_bytes());
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `value` has the reference's form: 64 lowercase hex digits.
pub(crate) fn well_formed(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Classifies and examines the installation (see the module
/// documentation), every database opened strictly read-only.
fn assess(installation: &Installation, report: &mut Examination) -> Result<Examined, Failure> {
    installation.inspect_only(true);
    let assessed = assess_inspecting(installation, report);
    installation.limit_opening(None);
    installation.inspect_only(false);
    assessed
}

fn assess_inspecting(installation: &Installation, report: &mut Examination) -> Result<Examined, Failure> {
    installation.admissible().map_err(Failure::Storage)?;
    // The authority's size first, within the connection allowance alone.
    let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
    let header = allocation::held(empty, CONNECTION_BYTES).map_err(Failure::Resources)?;
    installation.limit_opening(Some(0));
    let first = installation.examine();
    drop(header);
    let bytes = match first {
        Err(AuthError::Oversized { bytes }) => bytes,
        Ok((standing, opened)) => {
            report.standing = Some(standing_name(&standing).to_owned());
            if let Some((conn, _)) = opened {
                installation.close_checked(conn).map_err(Failure::Storage)?;
                // An authority of no text is no valid authority.
                return Err(Failure::Damaged(AuthError::Inconsistent));
            }
            return Err(Failure::Standing(standing));
        }
        Err(error) => {
            report.standing = Some(failure_name(&error));
            return Err(storage(error));
        }
    };
    // Then the validated opening within the allocation of that size, beside
    // the examination's own working set.
    let need = CONNECTION_BYTES
        .checked_add(standing_bytes(bytes))
        .and_then(|need| need.checked_add(REFERENCE_BYTES))
        .and_then(|need| need.checked_add(authority_copy(bytes)))
        .ok_or(Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication }))?;
    let facts = InstallationFacts { sizes: Sizes { authority: bytes, ..Sizes::default() }, installed: 0 };
    let _held = allocation::held(facts, need).map_err(Failure::Resources)?;
    installation.limit_opening(Some(bytes));
    let (standing, opened) = installation.examine().map_err(|error| {
        report.standing = Some(failure_name(&error));
        storage(error)
    })?;
    report.standing = Some(standing_name(&standing).to_owned());
    let Some((conn, mut authority)) = opened else {
        return Err(Failure::Standing(standing));
    };
    let counted = (|| -> Result<(Sizes, i64), AuthError> {
        let sizes = store::sizes(&conn)?;
        let sessions = conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .map_err(|e| store::sqlite(Object::Database, e))?;
        Ok((sizes, sessions))
    })();
    let closed = installation.close_checked(conn);
    let examined = (|| {
        closed.map_err(Failure::Storage)?;
        let (sizes, sessions) = counted.map_err(storage)?;
        let Standing::Established { installation: identity, store } = standing else {
            return Err(Failure::Standing(standing));
        };
        report.installation = Some(identity);
        report.store = Some(store);
        report.generation = Some(authority.generation);
        report.sessions = Some(sessions);
        let record = match evidence::read_record(&installation.root).map_err(storage)? {
            Some((record, _)) => record,
            None => return Err(Failure::Evidence),
        };
        report.version = Some(if record.binding.is_some() { 2 } else { 1 });
        report.binding = record.binding;
        if record.evidence != (Evidence::Active { installation: identity, store })
            || (authority.installation, authority.store, authority.retired) != (identity, store, false)
        {
            return Err(Failure::Evidence);
        }
        if !authority.enabled {
            return Err(Failure::Disabled);
        }
        let username = authority.operator_username.clone().ok_or(Failure::Damaged(AuthError::Inconsistent))?;
        report.username = Some(username.clone());
        let reference = reference(&record, identity, store, authority.generation, &username);
        report.reference = Some(reference.clone());
        Ok(Examined { installation: identity, store, generation: authority.generation, username, sizes, reference })
    })();
    scrub(&mut authority);
    examined
}

/// A standing that could not be established, named for the report.
fn failure_name(error: &AuthError) -> String {
    match error {
        error if *error == HOT_JOURNAL => "unresolved (hot rollback journal)".to_owned(),
        AuthError::Corrupt(Object::Database) => "database corrupt".to_owned(),
        AuthError::Inconsistent => "authority inconsistent".to_owned(),
        error => format!("not established ({error})"),
    }
}

/// The operator's examination (`--examine-authentication-reset`): never
/// changes credentials, sessions, lifecycle evidence or authority.
pub(crate) fn examine(installation: &Installation) -> Examination {
    let mut report = Examination::default();
    if let Err(failure) = assess(installation, &mut report) {
        report.reference = None;
        report.failure = Some(failure);
    }
    report
}

/// The ledger carrying the installation's approved allocation for its
/// examined sizes with the authority grown by the new credential and secret
/// (the replaced fields are not subtracted), and the reset's reservation in
/// it. Returns the grown authority's materialized bytes.
fn reserve(examined: &Examined) -> Result<(Arc<Ledger>, Reservation, u64), Failure> {
    let unsupported = Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication });
    let characters = (encoded_len() + 2 * SECRET_BYTES) as u64;
    let added = if examined.sizes.utf16 { 2 * characters } else { characters };
    let grown = Sizes { authority: examined.sizes.authority.checked_add(added).ok_or(unsupported.clone())?, ..examined.sizes };
    let bytes = grown.authority_bytes();
    let allocation = Allocation::calculate(InstallationFacts { sizes: grown, installed: 0 }, 1).map_err(Failure::Resources)?;
    let ledger = Arc::new(Ledger::new(allocation.apply(Capacities::new([])), || {}));
    let need = CONNECTION_BYTES
        .checked_add(standing_bytes(bytes))
        .and_then(|need| need.checked_add(reconstruction::ENTRY_BYTES))
        .and_then(|need| need.checked_add(state_bytes(bytes)))
        .ok_or(unsupported)?;
    let reservation = ledger
        .reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, need))])
        .map_err(|exhausted| Failure::Resources(ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }))?;
    Ok((ledger, reservation, bytes))
}

/// The bytes the reset reserves in Authentication for an authority of
/// `bytes` materialized bytes once grown: what the working-set measurement
/// compares with.
#[cfg(test)]
pub(crate) fn reserved_bytes(bytes: u64) -> u64 {
    CONNECTION_BYTES + standing_bytes(bytes) + reconstruction::ENTRY_BYTES + state_bytes(bytes)
}

/// The expected states of the transition, cleared when dropped.
struct Expected {
    before: Authority,
    after: Authority,
}

impl Drop for Expected {
    fn drop(&mut self) {
        scrub(&mut self.before);
        scrub(&mut self.after);
    }
}

/// The operator's reset (`--reset-authentication-credentials`), under the
/// ownership its caller established (see the module documentation).
pub(crate) fn reset(installation: &Installation, mut request: Request<'_>) -> Report {
    let mut report = Report {
        examination: Examination::default(),
        transition: Transition::None,
        generation_after: None,
        sessions_invalidated: None,
        failure: None,
    };
    if let Err(failure) = run(installation, &mut request, &mut report) {
        report.failure = Some(failure);
    }
    report
}

fn run(installation: &Installation, request: &mut Request<'_>, report: &mut Report) -> Result<(), Failure> {
    // The examination repeated under this command's own ownership; the
    // confirmations checked against its reference before anything else.
    let examined = assess(installation, &mut report.examination)?;
    if request.acknowledgement != examined.reference || request.confirmation != examined.reference {
        return Err(Failure::Reference);
    }
    let generation = examined.generation.checked_add(1).ok_or(Failure::Exhausted)?;
    report.generation_after = Some(generation);

    // The reservation holds everything from here on: the entry, the
    // computation, the fresh secret, the expected states and the
    // connections, one at a time.
    let (ledger, _reservation, bytes) = reserve(&examined)?;
    let (password, confirmation) = (request.entry)().map_err(Failure::Entry)?;
    let problems = credentials::new_password_problems(&password, &confirmation);
    drop(confirmation);
    if !problems.is_empty() {
        return Err(Failure::Password(problems));
    }
    let hash = reconstruction::derive(request.program, &password, &ledger).map_err(|failure| match failure {
        reconstruction::Failure::Resources(error) => Failure::Resources(error),
        reconstruction::Failure::Computation(error) => Failure::Computation(error),
        _ => Failure::Computation(computation::Failure::Protocol),
    })?;
    drop(password);
    let secret = secrets::session_secret().map_err(|error| Failure::Random(error.0))?;
    #[cfg(test)]
    if stop::hit(stop::Stop::BeforeTransaction) {
        return Err(Failure::Stopped(stop::Stop::BeforeTransaction));
    }

    // The ordinary validated opening, within the reservation: the authority
    // it admits must still be the examined one.
    installation.limit_opening(Some(bytes));
    let opened = installation.open();
    installation.limit_opening(None);
    let mut store = opened.map_err(storage)?;
    let expected = {
        let before = store.opened_authority().clone();
        let mut after = before.clone();
        after.password_hash = Some(String::from(hash.as_str()));
        after.session_secret = Some(String::from(secret.expose()));
        after.generation = generation;
        Expected { before, after }
    };
    drop(hash);
    drop(secret);
    let current = (expected.before.installation, expected.before.store, expected.before.retired, expected.before.enabled, expected.before.generation);
    if current != (examined.installation, examined.store, false, true, examined.generation)
        || expected.before.operator_username.as_deref() != Some(examined.username.as_str())
    {
        close(store);
        return Err(Failure::Superseded);
    }
    let octets = match store.sizes() {
        Ok(sizes) => sizes.authority,
        Err(error) => {
            close(store);
            return Err(storage(error));
        }
    };
    if !expected.after.consistent() || materialized(&expected.after) > bytes || materialized(&expected.before) > bytes {
        close(store);
        return Err(Failure::Resources(ServiceError::Capacity { resource: Resource::Authentication, never: true }));
    }

    // The authoritative transition: the expected before-state rechecked
    // inside the transaction, then the existing authority write (credential,
    // secret, generation and enabled mode in one row update, then every
    // session deleted).
    let mut counted = None;
    let outcome = store.transact(|tx| {
        if store::sizes(tx)?.authority != octets {
            return Ok(false);
        }
        let mut current = store::read_authority(tx)?;
        let unchanged = same(&current, &expected.before);
        scrub(&mut current);
        if !unchanged {
            return Ok(false);
        }
        let sessions: i64 = tx
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .map_err(|e| store::sqlite(Object::Database, e))?;
        counted = Some(sessions);
        write_authority(tx, &expected.after)?;
        Ok(true)
    });
    match outcome {
        Outcome::Committed(true) => {
            report.sessions_invalidated = counted;
            close(store);
            match observe(installation, &expected, counted, bytes) {
                Transition::Applied => {
                    report.transition = Transition::Applied;
                    Ok(())
                }
                _ => {
                    report.transition = Transition::Unresolved;
                    Err(Failure::Unverified)
                }
            }
        }
        Outcome::Committed(false) => {
            report.transition = Transition::Superseded;
            close(store);
            Err(Failure::Superseded)
        }
        Outcome::RolledBack(error) => {
            report.transition = Transition::RolledBack;
            close(store);
            Err(Failure::RolledBack(error))
        }
        Outcome::Uncertain(_) => {
            // The store and the installation are fenced; reconciliation
            // reopens only after the original connection's checked closure.
            close(store);
            report.transition = observe(installation, &expected, counted, bytes);
            match report.transition {
                Transition::Applied => {
                    report.sessions_invalidated = counted;
                    Ok(())
                }
                Transition::NotApplied => Err(Failure::NotApplied),
                _ => Err(Failure::Uncertain),
            }
        }
    }
}

/// Closes the store checked. A failure leaves its connection in the
/// installation's custody (connected and fenced), which the reopening and
/// the caller's release settle or report.
fn close(store: AuthenticationStore<'_>) {
    let _ = store.close();
}

/// The bytes `authority`'s text holds once read.
fn materialized(authority: &Authority) -> u64 {
    let optional = |text: &Option<String>| text.as_ref().map_or(0, String::len);
    let activation = if authority.retired { "retired" } else { "eligible" };
    (2 * 32 + activation.len() + optional(&authority.operator_username) + optional(&authority.password_hash) + optional(&authority.session_secret) + authority.csrf_pepper.len())
        as u64
}

/// Observes the transition through a checked reopening under the same
/// ownership: the installation's custody settled first (the original
/// connection closed), the ordinary validated classification (which settles a
/// hot journal an uncertain transaction left), the ordinary opening within
/// `limit`, then the complete state read in a transaction that writes
/// nothing. Applied: the complete after-state and no session. Not applied:
/// the complete before-state and, where counted, as many sessions. Anything
/// else, or no checked reopening, is unresolved; a generation alone never
/// decides.
fn observe(installation: &Installation, expected: &Expected, counted: Option<i64>, limit: u64) -> Transition {
    #[cfg(test)]
    if stop::hit(stop::Stop::Reopening) {
        return Transition::Unresolved;
    }
    let identity = (expected.before.installation, expected.before.store);
    installation.limit_opening(Some(limit));
    let reopened = (|| {
        match installation.standing()? {
            Standing::Established { installation: i, store: s } if (i, s) == identity => {}
            _ => return Ok(None),
        }
        installation.open().map(Some)
    })();
    installation.limit_opening(None);
    let Ok(Some(mut store)) = reopened else {
        return Transition::Unresolved;
    };
    let outcome = store.transact(|tx| {
        let Some(mut current) = store::read_authority_within(tx, limit)? else {
            return Ok(Transition::Unresolved);
        };
        let sessions: i64 = tx
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .map_err(|e| store::sqlite(Object::Database, e))?;
        let observed = if same(&current, &expected.after) && sessions == 0 {
            Transition::Applied
        } else if same(&current, &expected.before) && counted.is_none_or(|counted| counted == sessions) {
            Transition::NotApplied
        } else {
            Transition::Unresolved
        };
        scrub(&mut current);
        Ok(observed)
    });
    let closed = store.close();
    match (outcome, closed) {
        (Outcome::Committed(observed), Ok(())) => observed,
        _ => Transition::Unresolved,
    }
}

/// Reads the new password and its confirmation from the controlling
/// terminal: the WP7-B entry.
pub(crate) fn terminal_entry() -> Result<(CredentialText, CredentialText), terminal::EntryError> {
    reconstruction::terminal_entry()
}

#[cfg(test)]
mod tests;
