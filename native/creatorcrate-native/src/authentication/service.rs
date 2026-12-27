//! The native authentication authority and service (NAA-WP3-D03/D05,
//! NAA-WP3-C1-D01 to C1-D05): dormant and transport-independent.
//!
//! **Authority.** [`AuthenticationAuthority`] is the surviving holder,
//! owned by the native execution session (its composition belongs to
//! DBF-L4-WP2B): it owns the [`Installation`] (exclusion and store
//! identity) and every outstanding authentication obligation: admission
//! and retirement standing, accepted operations and their computations,
//! children and prepared results, the login throttle and its claims,
//! uncertain mutations and their facts, established results awaiting
//! delivery (an issued token among them) and every resource reservation.
//! [`AuthenticationService`] is its subordinate interface: it borrows the
//! authority, owns only the one private connection, and can be dropped on
//! any path, early return or failure without losing anything the authority
//! holds. Settlement ([`AuthenticationAuthority::settle`]) borrows the
//! authority and never consumes it; release
//! ([`AuthenticationAuthority::release`]) is possible only once settlement
//! has left nothing outstanding.
//!
//! **Operations.** Login, password change, enablement and disablement are
//! accepted operations, owned by the authority from acceptance to terminal
//! settlement; the caller holds an [`Accepted`] handle and advances it with
//! [`AuthenticationService::poll`], which never blocks. A login first
//! claims its throttle key for its own identity; a contended key leaves it
//! pending, holding no transaction. Every accepted operation reserves its
//! [`Resource::Authentication`] and [`Resource::AuthenticationSettlement`]
//! needs at acceptance, sized from the inputs' actual capacities and the
//! authority's stored sizes before anything is read, and its
//! [`Resource::CredentialComputations`] need before its child is created;
//! no capacity is ever waited for while a transaction is open. The
//! expensive work runs in a child process ([`super::computation`]); its
//! result is completed in one short `BEGIN IMMEDIATE` transaction that
//! re-reads the authority and commits only against the snapshot it
//! verified. A handle dropped, or explicitly abandoned, interrupts the
//! operation: its child is killed and reaped, its claim released without a
//! record, its reservations returned.
//!
//! **Outcomes.** A mutation commits, is verifiably rolled back, or is
//! uncertain. An uncertain mutation's facts, its throttle claim and what it
//! would release (an issued token) stay in the authority under a private
//! identity bound to the authority's lifetime, its operation and its kind;
//! the caller's [`Uncertain`] names it and can be neither forged nor
//! matched to another mutation. Before any further use the store is
//! reopened through the owner's standing and each mutation's own
//! postcondition read: applied, not applied, or unresolved, which keeps
//! every operation refused. Storage standing never clears this fence: only
//! the observation does. An established outcome is delivered once
//! ([`AuthenticationService::resolve`]). Nothing is retried.
//!
//! **Sessions.** Persistent rows keyed by the session identifier; a fixed
//! absolute expiration set at issuance from the transaction's own time and
//! refused once `expires_at <= now`, `now` sampled inside the authoritative
//! transaction (an unreadable timestamp is never valid); no renewal; an
//! expired row is removed when found. Expired rows are swept at most every
//! fifteen minutes once established, first when a token lookup or the
//! owner's driving finds the sweep due; expiration never depends on the
//! sweep. The sweep uses only the authority's standing maintenance
//! reservation (one Authentication and one settlement unit, reserved at
//! establishment), never fresh admission, so saturated ordinary capacity
//! cannot hold it back; its schedule advances only once its removal is
//! established (committed, or reconciled as applied), and a failed attempt
//! is retried at the next command rather than skipped for an interval. A
//! session is valid only while authentication is enabled and its operator
//! and generation are the authority's.
//!
//! **Capacity.** Every refusal is classified against complete simultaneous
//! demand, not the increment alone: the authority's standing (its holder's
//! tables, its own tables, connection allowance, one materialized
//! authority and the maintenance reservation), what the operation already
//! holds, what it asks and the short-operation headroom it must leave.
//! Demand that can never fit beside that is a resource limit
//! ([`ServiceError::Capacity`] `never`); only demand that waiting can
//! satisfy is reported as in use. An authority whose standing, smallest
//! credential operation, settlement, maintenance and stored credential's
//! computation cannot fit the configured envelope is refused normal
//! establishment as [`ServiceError::Unsupported`], distinct from damage, an
//! invalid credential or a busy database, and nothing stored is changed or
//! disabled (C4-D03). A reopened one that can be held but cannot operate
//! normally serves recovery only: reconciliation, delivery, maintenance,
//! logout and invalidation, never a credential operation or a session
//! resolution.
//!
//! **Completion ownership (C4-D01, C4-D02).** Everything an accepted
//! operation needs to its end is reserved before it is accepted. Its cover
//! ([`Cover`]) holds room for the largest authority and session row that can
//! exist while it is outstanding: the stored sizes grown by what every
//! outstanding authority-changing operation may still add. An
//! authority-changing operation reserves, before its acceptance, the bound
//! of its own growth for every outstanding operation that has not read its
//! snapshot, and the standing its result needs (its entitlement), and is
//! accepted only if the authority it may produce could operate normally;
//! before it commits, the actual result is checked again, and an
//! entitlement whose commitment is or may be applied joins the standing.
//! Preparation, completion, reconciliation and delivery therefore never need
//! fresh admission; accepted work waits only for computation capacity in
//! use, whose every need was checked to fit before acceptance.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension as _, Transaction};
use base64::Engine as _;
use zeroize::{Zeroize as _, Zeroizing};

use super::allocation::InstallationFacts;
use super::computation::{self, Answer, Failure, Job, Request, Step, RESPONSE_MAX};
use super::credentials::{self, CredentialText, PasswordProblem, Verified, new_password_problems, normalize_username, username_string};
use super::evidence::Identity;
use super::launch::Program;
#[cfg(test)]
use super::launch::Reaped;
use super::secrets::{self, RandomError, SecretText};
use super::admission::{
    Action, Authorization, Binding, CapabilityDigest, CreationBinding, CreationParts, Gate, Owner, Principal, Purpose,
};
use super::security::{self, Security};
use super::store::{self, AuthenticationStore, Authority, Interruption, Outcome, Sizes};
use super::throttle::{Claimed, Clock, Key, LoginThrottle};
use super::{AuthError, Installation, Object, Standing};
use crate::jobs::resources::{Class, Exhausted, Ledger, Need, Reservation, Resource};

pub(crate) mod fixed;
pub(crate) mod ticket;

pub(crate) const CLEANUP_INTERVAL_MS: i64 = 15 * 60 * 1000;
pub(crate) const DEFAULT_SESSION_HOURS: u32 = 24;
pub(crate) const MAX_SESSION_HOURS: u32 = 720;
const HOUR_MS: i64 = 60 * 60 * 1000;
/// The largest magnitude of a JavaScript `Date` (ECMAScript time values).
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;

/// The session lifetime: a whole number of hours from 1 to 720
/// (`SESSION_TTL_HOURS`, default 24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    lifetime_ms: i64,
}

impl Settings {
    pub(crate) fn new(session_hours: u32) -> Option<Settings> {
        (1..=MAX_SESSION_HOURS)
            .contains(&session_hours)
            .then(|| Settings { lifetime_ms: i64::from(session_hours) * HOUR_MS })
    }
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { lifetime_ms: i64::from(DEFAULT_SESSION_HOURS) * HOUR_MS }
    }
}

/// `Date.prototype.toISOString` of `ms`: `YYYY-MM-DDTHH:MM:SS.sssZ`, or a
/// signed six-digit year outside 0 to 9999. `None` outside a `Date`'s range.
pub(crate) fn iso_timestamp(ms: i64) -> Option<String> {
    if !(-MAX_TIME_MS..=MAX_TIME_MS).contains(&ms) {
        return None;
    }
    let days = ms.div_euclid(86_400_000);
    let of_day = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs())
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    ))
}

/// The instant a timestamp in exactly [`iso_timestamp`]'s form names, or
/// `None` for anything else (no other form is ever valid for expiry).
pub(crate) fn parse_iso_timestamp(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let (year, rest) = match bytes.first()? {
        b'+' | b'-' if bytes.len() > 7 => {
            let digits = std::str::from_utf8(&bytes[1..7]).ok()?;
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value: i64 = digits.parse().ok()?;
            let year = if bytes[0] == b'-' { -value } else { value };
            if (0..=9999).contains(&year) {
                return None;
            }
            (year, &bytes[7..])
        }
        _ if bytes.len() > 4 => {
            let digits = std::str::from_utf8(&bytes[..4]).ok()?;
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (digits.parse().ok()?, &bytes[4..])
        }
        _ => return None,
    };
    let rest = std::str::from_utf8(rest).ok()?;
    let r = rest.as_bytes();
    if r.len() != 20 || r[0] != b'-' || r[3] != b'-' || r[6] != b'T' || r[9] != b':' || r[12] != b':' || r[15] != b'.' || r[19] != b'Z' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let field = &rest[range];
        field.bytes().all(|b| b.is_ascii_digit()).then(|| field.parse().ok())?
    };
    let (month, day) = (number(1..3)?, number(4..6)?);
    let (hour, minute, second, milli) = (number(7..9)?, number(10..12)?, number(13..15)?, number(16..19)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month) || day < 1 || day > month_days[(month - 1) as usize] || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let ms = days_from_civil(year, month, day) * 86_400_000 + ((hour * 60 + minute) * 60 + second) * 1000 + milli;
    (-MAX_TIME_MS..=MAX_TIME_MS).contains(&ms).then_some(ms)
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Whether a stored expiration no longer admits its session at `now`.
fn expired(expires_at: &str, now: i64) -> bool {
    parse_iso_timestamp(expires_at).is_none_or(|expiry| expiry <= now)
}

/// A persistent session row as stored.
#[derive(Clone, PartialEq, Eq)]
struct SessionRow {
    id: String,
    operator_username: String,
    csrf_secret: Zeroizing<String>,
    created_at: String,
    expires_at: String,
    generation: i64,
}

fn read_session(tx: &Transaction<'_>, id: &str) -> Result<Option<SessionRow>, AuthError> {
    tx.query_row(
        "SELECT id, operator_username, csrf_secret, created_at, expires_at, generation FROM sessions WHERE id = ?1",
        [id],
        |row| {
            Ok(SessionRow {
                id: row.get(0)?,
                operator_username: row.get(1)?,
                csrf_secret: Zeroizing::new(row.get(2)?),
                created_at: row.get(3)?,
                expires_at: row.get(4)?,
                generation: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|e| store::sqlite(Object::Database, e))
}

pub(super) fn write_authority(tx: &Transaction<'_>, after: &Authority) -> Result<(), AuthError> {
    let changed = tx
        .execute(
            "UPDATE authority SET enabled = ?1, operator_username = ?2, password_hash = ?3, session_secret = ?4,
                                  generation = ?5 WHERE id = 1",
            rusqlite::params![
                after.enabled,
                after.operator_username,
                after.password_hash,
                after.session_secret,
                after.generation
            ],
        )
        .map_err(|e| store::sqlite(Object::Database, e))?;
    if changed != 1 {
        return Err(AuthError::Inconsistent);
    }
    tx.execute("DELETE FROM sessions", []).map_err(|e| store::sqlite(Object::Database, e))?;
    #[cfg(test)]
    fail_point()?;
    Ok(())
}

#[cfg(test)]
fn fail_point() -> Result<(), AuthError> {
    use super::service_tests::fault::{Fault, take};
    if take(Fault::BodyFails) { Err(AuthError::Simulated) } else { Ok(()) }
}

/// A failure of the authority or service, with no secret, credential, token
/// or record contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServiceError {
    Storage(AuthError),
    /// An uncertain mutation's outcome is not established: every operation
    /// is refused until it is.
    Unresolved,
    /// Admission is closed.
    AdmissionClosed,
    Random(RandomError),
    /// The ledger refused the operation's resources; `never` when no
    /// release could ever make room (no capacity is configured for it).
    Capacity { resource: Resource, never: bool },
    /// The credential computation ended without an answer.
    Computation(Failure),
    /// A handle of another authority.
    Foreign,
    /// The handle's operation, or the outcome it names, was already settled
    /// or delivered.
    Settled,
    /// The clock is outside the range of a JavaScript `Date`.
    Clock,
    /// Reopening found an installation other than the one opened.
    Replaced,
    /// The authentication owner's thread could not be started (`errno`).
    Owner(i32),
    /// This installation's authority cannot be served safely within the
    /// configured capacity of `resource`: its standing, its smallest
    /// credential operation, settlement, maintenance or the computation its
    /// stored credential needs cannot fit beside one another. A resource
    /// incompatibility of the installation (resolved by the operator, WP4),
    /// never damage or an invalid credential; nothing stored is changed.
    Unsupported { resource: Resource },
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::Storage(error) => write!(f, "authentication storage: {error}"),
            ServiceError::Unresolved => f.write_str("an authentication mutation's outcome is unresolved"),
            ServiceError::AdmissionClosed => f.write_str("authentication admission is closed"),
            ServiceError::Random(_) => f.write_str("kernel randomness unavailable"),
            ServiceError::Capacity { resource, never } => {
                write!(f, "authentication {} capacity {}", resource.name(), if *never { "absent" } else { "in use" })
            }
            ServiceError::Computation(failure) => write!(f, "credential computation failed: {failure:?}"),
            ServiceError::Foreign => f.write_str("handle of another authentication authority"),
            ServiceError::Settled => f.write_str("authentication operation already settled"),
            ServiceError::Clock => f.write_str("clock outside the representable range"),
            ServiceError::Replaced => f.write_str("authentication installation or store replaced"),
            ServiceError::Owner(errno) => write!(f, "the authentication owner could not start (errno {errno})"),
            ServiceError::Unsupported { resource } => {
                write!(f, "the authentication {} capacity cannot serve this installation's authority", resource.name())
            }
        }
    }
}

impl std::error::Error for ServiceError {}

fn capacity(exhausted: Exhausted) -> ServiceError {
    ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }
}

/// A demand too large to count: never satisfiable.
const UNCOUNTABLE: ServiceError = ServiceError::Capacity { resource: Resource::Authentication, never: true };

/// The checked sum of `parts`.
pub(super) fn total(parts: &[u64]) -> Result<u64, ServiceError> {
    parts.iter().try_fold(0u64, |sum, part| sum.checked_add(*part)).ok_or(UNCOUNTABLE)
}

/// `count` copies of `bytes`, checked.
pub(super) fn times(count: u64, bytes: u64) -> u64 {
    count.checked_mul(bytes).unwrap_or(u64::MAX)
}

/// A private copy of the authority, its secrets cleared on release.
#[derive(Clone, PartialEq, Eq)]
struct Snapshot(Authority);

impl Drop for Snapshot {
    fn drop(&mut self) {
        for text in [&mut self.0.password_hash, &mut self.0.session_secret] {
            if let Some(text) = text {
                text.zeroize();
            }
        }
        self.0.csrf_pepper.zeroize();
    }
}

/// A session a caller resolved, by which it names itself as the initiator
/// of a protected mutation; revalidated whenever it is relied on.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionRef {
    id: String,
    generation: i64,
}

impl SessionRef {
    /// The bytes it holds.
    pub(crate) fn held_bytes(&self) -> u64 {
        (self.id.capacity() + std::mem::size_of::<SessionRef>()) as u64
    }

    /// The length of its identifier, as a receiver declares it before
    /// materializing one ([`super::owner::Sizing`]).
    pub(crate) fn id_bytes(&self) -> u64 {
        self.id.len() as u64
    }
}

impl fmt::Debug for SessionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRef").field("generation", &self.generation).finish_non_exhaustive()
    }
}

/// The operation type whose intent is named by its own two texts
/// (`project-asset-category-creation-operations.js`).
pub(crate) const DISABLED_CATEGORY_CREATION: &str = "projects.asset-category.disabled.create";

/// One request's own authority evidence, as the web layer received it:
/// its session cookie (authentication enabled), its visitor cookie
/// (disabled), its submitted CSRF token, the one action and target it is
/// for and, for a keyed creation, the ticket and intent it submits. A
/// helper's request ([`Purpose::Capability`]) has only its capability, in the
/// place of the session cookie. An
/// absent value is empty. Nothing here is trusted: the authority decides
/// from it ([`AuthenticationService::authorize`]).
pub(crate) struct Evidence {
    pub(crate) session: Zeroizing<String>,
    pub(crate) visitor: Zeroizing<String>,
    pub(crate) csrf: Zeroizing<String>,
    pub(crate) binding: Binding,
    pub(crate) creation: Option<Box<CreationEvidence>>,
}

impl Evidence {
    /// The bytes its texts and its creation's holder hold, allocation
    /// overhead included.
    pub(crate) fn held_bytes(&self) -> u64 {
        let text = |text: &Zeroizing<String>| text.capacity() as u64;
        let creation = self.creation.as_deref().map_or(0, |c| {
            std::mem::size_of::<CreationEvidence>() as u64
                + crate::specification::ALLOCATION_OVERHEAD
                + text(&c.ticket)
                + text(&c.operation_type)
                + text(&c.target_scope)
                + text(&c.display_name)
                + text(&c.directory_slug)
        });
        text(&self.session) + text(&self.visitor) + text(&self.csrf) + creation
    }
}

/// A keyed creation's submitted ticket and intent (as
/// [`CreationParts`] places it), each the UTF-8 encoding Node.js makes of the
/// submitted string; cleared on release.
pub(crate) struct CreationEvidence {
    pub(crate) ticket: Zeroizing<String>,
    pub(crate) operation_type: Zeroizing<String>,
    pub(crate) target_scope: Zeroizing<String>,
    pub(crate) display_name: Zeroizing<String>,
    pub(crate) directory_slug: Zeroizing<String>,
}

/// What an authorization's transient allocations beyond its reads, its keys
/// and its creation's sort workspace can hold at once: a ticket's decoded
/// payload and its verified claims (each within the ticket format's bound),
/// and the owner key, installation, fingerprint and CSRF texts derived to be
/// compared, each with its allocation overhead.
const AUTHORIZE_WORKING_BYTES: u64 =
    2 * (security::TICKET_TEXT_BYTES as u64) + 8 * (64 + crate::specification::ALLOCATION_OVERHEAD);

/// The canonical intent of a keyed disabled category creation
/// (`project-asset-category-creation-operations.js`).
fn creation_fields(creation: &CreationEvidence) -> [(&'static str, security::IntentValue<'_>); 3] {
    [
        ("displayName", security::IntentValue::Text(&creation.display_name)),
        ("directorySlug", security::IntentValue::Text(&creation.directory_slug)),
        ("enabled", security::IntentValue::Boolean(false)),
    ]
}

/// What deriving the fingerprint of `creation` holds beyond its texts: a
/// disabled category's sort order, or any other type's decoded canonical
/// intent. `None` if it cannot even be counted.
fn fingerprint_workspace(creation: &CreationEvidence) -> Option<u64> {
    if creation.operation_type.as_str() == DISABLED_CATEGORY_CREATION {
        return security::Intent::sort_workspace(&creation_fields(creation));
    }
    Some(creation.display_name.len() as u64 + crate::specification::ALLOCATION_OVERHEAD)
}

/// The binding of a keyed creation: the ticket verified for the owner derived
/// from the request's own principal, and the fingerprint derived from the
/// intent the request will submit, in the workspace its authorization
/// reserved before anything was built. Only a type the Core completes has one.
fn bind_creation(
    keys: &Security<'_>,
    creation: &CreationEvidence,
    session: Option<&ResolvedSession>,
    visitor: Option<security::Visitor<'_>>,
    workspace: u64,
) -> Result<CreationBinding, Denied> {
    let category = creation.operation_type.as_str() == DISABLED_CATEGORY_CREATION;
    let completed = crate::persistence::creation::Kind::of(&creation.operation_type, &creation.target_scope).is_some();
    if !category && (!completed || !creation.directory_slug.is_empty()) {
        return Err(Denied::Creation);
    }
    let owner = match (session, visitor) {
        (Some(session), _) => keys.creation_owner_key(security::CreationOwner::Operator(session)),
        (None, Some(visitor)) => keys.creation_owner_key(security::CreationOwner::Visitor(visitor)),
        (None, None) => None,
    };
    let Some(owner) = owner else { return Err(Denied::Owner) };
    let verified = keys
        .verify_creation_ticket(&creation.ticket, &owner, &creation.operation_type, &creation.target_scope)
        .map_err(Denied::Ticket)?;
    let fingerprint = if category {
        let fields = creation_fields(creation);
        match security::Intent::within(&fields, workspace) {
            Ok(intent) => keys.payload_fingerprint(&creation.operation_type, &intent).ok(),
            Err(_) => None,
        }
    } else {
        let canonical = base64::engine::general_purpose::STANDARD.decode(creation.display_name.as_bytes()).map(Zeroizing::new);
        canonical.ok().and_then(|canonical| keys.canonical_fingerprint(&creation.operation_type, &canonical).ok())
    };
    let Some(fingerprint) = fingerprint else { return Err(Denied::Fingerprint) };
    let capability = match verified.capability() {
        security::Capability::Deliver => "deliver",
        security::Capability::Verify => "verify",
    };
    Ok(CreationBinding::of(&CreationParts {
        owner_key: owner.as_str(),
        operation_id: verified.operation_id(),
        generation: verified.generation(),
        operation_type: verified.operation_type(),
        target_scope: verified.target_scope(),
        admission_deadline: verified.admission_deadline(),
        capability,
        fingerprint_version: 1,
        fingerprint: &fingerprint.hex(),
        display_name: &creation.display_name,
        directory_slug: &creation.directory_slug,
    }))
}

/// Why a request's evidence establishes no authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Denied {
    /// Authentication is enabled and the evidence names no valid session.
    Unauthenticated,
    /// A state change without its own valid CSRF evidence.
    Csrf,
    /// A creation of a type the Core does not complete, or not a state
    /// change.
    Creation,
    /// A helper's request without anything that has the form of a capability.
    Capability,
    /// No creation owner resolves for the principal.
    Owner,
    Ticket(security::TicketRefusal),
    /// The intent's fingerprint cannot be derived.
    Fingerprint,
    /// Already consumed by its one acceptance.
    Consumed,
}

impl Denied {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Denied::Unauthenticated => "unauthenticated",
            Denied::Csrf => "csrf_invalid",
            Denied::Creation => "creation_invalid",
            Denied::Capability => "capability_invalid",
            Denied::Owner => "creation_owner_unresolved",
            Denied::Ticket(refusal) => refusal.code(),
            Denied::Fingerprint => "fingerprint_refused",
            Denied::Consumed => "authorization_consumed",
        }
    }
}

/// A valid session: what the outgoing `getSession` returns. Its fields are
/// confined to the authentication module (NAA-WP5-A receivers): outside it the
/// operator identity is read-only and the CSRF secret is reachable only
/// through the fixed-purpose derivations ([`super::security`]).
pub(crate) struct ResolvedSession {
    pub(in crate::authentication) operator_username: String,
    pub(in crate::authentication) csrf_secret: SecretText,
    pub(in crate::authentication) expires_at: String,
    pub(in crate::authentication) session: SessionRef,
}

impl ResolvedSession {
    pub(crate) fn operator_username(&self) -> &str {
        &self.operator_username
    }

    pub(crate) fn expires_at(&self) -> &str {
        &self.expires_at
    }

    /// The session by which a caller names itself as the initiator of a
    /// protected mutation; revalidated by the mutation itself.
    pub(crate) fn session(&self) -> &SessionRef {
        &self.session
    }
}

/// The authority's enablement standing: whether authentication
/// is enabled and whether the installation can operate normally. Nothing of
/// the authority's secrets or credential is in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Enablement {
    pub(crate) enabled: bool,
    pub(crate) operational: bool,
}

#[cfg(test)]
impl ResolvedSession {
    /// A resolved session with the given operator and CSRF secret, for
    /// derivation vectors only.
    pub(crate) fn fixture(operator_username: &str, csrf_secret: &str) -> ResolvedSession {
        ResolvedSession {
            operator_username: operator_username.to_owned(),
            csrf_secret: SecretText::new(Zeroizing::new(csrf_secret.to_owned())),
            expires_at: String::new(),
            session: SessionRef { id: String::new(), generation: 0 },
        }
    }
}

impl fmt::Debug for ResolvedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSession").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// A newly issued session: its raw token, released only once its row is
/// established.
pub(crate) struct IssuedSession {
    pub(crate) token: SecretText,
    pub(crate) expires_at: String,
    pub(crate) session: SessionRef,
}

impl fmt::Debug for IssuedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedSession").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// Why an operation was refused, with nothing of its inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The throttle key is limited; no failure was added.
    Throttled { retry_after_ms: i64 },
    /// The generic login failure (the outgoing implementation never says
    /// which field was wrong); a throttle failure was recorded.
    LoginFailed,
    AuthenticationDisabled,
    AlreadyEnabled,
    AlreadyDisabled,
    CurrentPasswordIncorrect,
    InvalidNewCredentials { username_invalid: bool, password: Vec<PasswordProblem> },
    /// The authority changed after the snapshot the verification used.
    Superseded,
    /// The initiating session is no longer valid.
    InitiatingSessionInvalid,
    /// The authentication generation cannot advance (checked, never wrapped).
    GenerationExhausted,
}

/// A mutation whose commitment is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MutationKind {
    Issuance,
    Logout,
    Invalidation,
    PasswordChange,
    Enablement,
    Disablement,
    Cleanup,
}

/// The lifetime of one authority: its address is the identity mutations
/// are bound to.
struct Lifetime;

/// The private identity of one mutation: the authority's lifetime, the
/// accepted operation and the mutation's kind. Compared by address only;
/// nothing outside this module can construct one.
struct MutationIdentity {
    lifetime: Rc<Lifetime>,
    operation: u64,
    kind: MutationKind,
}

/// An uncertain mutation's ticket. It names the mutation through its
/// private identity only: what the mutation would release (a token) and
/// its throttle claim stay in the authority until reconciliation
/// establishes its outcome, which [`AuthenticationService::resolve`]
/// delivers once.
pub(crate) struct Uncertain {
    identity: Rc<MutationIdentity>,
}

impl Uncertain {
    pub(crate) fn kind(&self) -> MutationKind {
        self.identity.kind
    }
}

impl fmt::Debug for Uncertain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Uncertain").field("kind", &self.identity.kind).finish_non_exhaustive()
    }
}

/// What reconciliation established for an uncertain mutation.
#[derive(Debug)]
pub(crate) enum Resolution {
    /// Applied: its completion, delivered once (an issued session's token
    /// with it).
    Applied(Completion),
    NotApplied,
    /// The actual state establishes neither: affected authority stays
    /// refused.
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    Applied,
    NotApplied,
    Unresolved,
}

/// How an operation ended.
#[derive(Debug)]
pub(crate) enum Completion {
    SessionIssued(IssuedSession),
    LoggedOut(bool),
    Invalidated,
    PasswordChanged,
    Enabled,
    Disabled,
    /// A maintenance mutation (cleanup, expired-row removal) took effect.
    Applied,
    Refused(Refusal),
    Uncertain(Uncertain),
}

/// What one maintenance pass did ([`AuthenticationService::maintain`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Maintained {
    /// No sweep is due.
    NotDue,
    /// Due, but an attempt failed since the last command: attempted again
    /// at the next one.
    Deferred,
    /// Expired rows removed and committed (how many); the schedule advanced.
    Swept(usize),
    /// The removal's commitment is unknown: in custody, reconciled before
    /// further use; the schedule advances only if it was applied.
    Uncertain,
    /// The store was not ready or the transaction rolled back: still due.
    Failed,
}

/// The facts an uncertain mutation's postcondition is read against.
enum Expect {
    /// An issued session: the identifier (a keyed digest of a fresh
    /// token), its fields fixed before the transaction, and the authority
    /// it was issued under.
    Issued { id: String, operator: String, csrf: Zeroizing<String>, generation: i64, before: Snapshot },
    Removed { prior: SessionRow },
    Authority { before: Snapshot, after: Snapshot },
    Cleaned { cutoff: String },
}

/// An uncertain mutation in the authority's custody.
struct Pending {
    identity: Rc<MutationIdentity>,
    expect: Expect,
    /// The token an applied issuance releases.
    token: Option<IssuedSession>,
    /// The issuing login's throttle claim: success recorded only once the
    /// issuance is established; released without a record if it was not
    /// applied.
    claim: Option<Key>,
    /// Whether a caller holds an [`Uncertain`] for it (maintenance
    /// mutations have none).
    handed: bool,
    settlement: Reservation,
}

/// An established outcome awaiting its single delivery.
struct Delivery {
    identity: Rc<MutationIdentity>,
    resolution: Option<Resolution>,
    /// Held, never read, until the outcome is delivered or discarded.
    settlement: Reservation,
}

/// What a login, change, enablement or disablement still has to do.
enum Work {
    Login { username: CredentialText, password: CredentialText, key: Key },
    Change { session: SessionRef, current: CredentialText, new: CredentialText, confirmation: CredentialText },
    Enable { username: String, password: CredentialText },
    Disable { session: SessionRef, username: CredentialText, current: CredentialText },
}

/// What completion needs once the computation has answered.
enum Facts {
    Login { username_matches: bool },
    /// `problems` of the replacement password, reported only after the
    /// current password verified.
    Change { session: SessionRef, problems: Vec<PasswordProblem> },
    Enable { username: String },
    Disable { session: SessionRef, username_matches: bool },
}

/// An accepted operation's stage.
enum Stage {
    /// A login waiting for its throttle key, holding nothing else.
    Claiming(Work),
    /// To be snapshotted and prepared.
    Ready(Work),
    /// Prepared: waiting for its computation's capacity. `octets` is the
    /// stored size of the authority the snapshot was read from.
    Prepared { snapshot: Snapshot, octets: u64, facts: Facts, request: Zeroizing<Vec<u8>>, child_bytes: u64 },
    /// Its child in custody.
    Computing { snapshot: Snapshot, octets: u64, facts: Facts, job: Job, computation: Reservation },
    /// Abandoned with a child still to be reaped.
    Interrupting { job: Job, computation: Reservation },
}

/// An accepted operation, owned by the authority until terminal
/// settlement.
struct Operation {
    id: u64,
    stage: Stage,
    /// The throttle key this operation holds (owner: its `id`).
    claim: Option<Key>,
    /// The largest authority and session row its reservations hold room
    /// for: everything that can exist while it is outstanding (C4-D01).
    covered: Cover,
    /// The copies of the authority its parent need counts, by which a later
    /// transition tops it up.
    copies: u64,
    /// For an authority-changing operation, the most its commitment can add
    /// to the stored authority (C4-D02); zero otherwise.
    growth: u64,
    /// For an operation that verifies the stored credential, what its
    /// computation needs if that credential is one the writer derived: a
    /// transition that would store one is accepted only if this fits.
    writer_child: u64,
    reservation: Reservation,
    settlement: Reservation,
    /// What later transitions reserved for it before their acceptance, so
    /// that it never needs fresh capacity for their growth. Ordinary.
    covering: Reservation,
    /// For an authority-changing operation, the standing growth its
    /// committed authority needs: merged into the authority's standing once
    /// the commitment is or may be applied, returned otherwise.
    entitlement: Reservation,
    abandoned: bool,
}

/// What an operation's reservations hold room for (C4-D01): the
/// materialized authority text and largest session row. Fixed at acceptance
/// from the stored sizes and the growth every outstanding transition may
/// still commit; raised, with its reservations, before a later transition
/// is accepted. No authority or session row larger than this can exist
/// while the operation is outstanding, so its preparation, completion and
/// settlement never need fresh admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cover {
    pub(crate) authority: u64,
    pub(crate) session: u64,
}

impl Operation {
    /// Whether it has not read its snapshot yet: whatever it reads later
    /// must be within its cover. One that has read it only compares stored
    /// sizes with the snapshot's afterwards, materializing nothing larger.
    fn unread(&self) -> bool {
        matches!(self.stage, Stage::Claiming(_) | Stage::Ready(_))
    }

    /// The parent and settlement bytes raising its cover by `growth` needs.
    /// Only the authority grows: the session row bound already holds any
    /// operator a transition can store ([`issuable`]).
    fn top_up(&self, growth: u64) -> (u64, u64) {
        let raised = self.raised(growth);
        let settlement = settlement_bytes(raised.authority, raised.session)
            .saturating_sub(settlement_bytes(self.covered.authority, self.covered.session));
        (times(self.copies, growth), settlement)
    }

    fn raised(&self, growth: u64) -> Cover {
        Cover { authority: self.covered.authority.saturating_add(growth), session: self.covered.session }
    }
}

/// What a settled computation's child reported, for measurement. Kept only
/// in qualification builds: production keeps no history.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Observation {
    pub(crate) child_bytes: u64,
    pub(crate) reaped: Option<Reaped>,
    pub(crate) elapsed: Duration,
}

/// The most observations a qualification build keeps: the latest ones,
/// in a table allocated once, so even its measurements never grow.
#[cfg(test)]
const OBSERVED: usize = 64;

#[cfg(test)]
fn record(observations: &mut Vec<Observation>, observation: Observation) {
    if observations.len() == OBSERVED {
        observations.remove(0);
    }
    observations.push(observation);
}

/// The authority's outstanding obligations. Every table is allocated once,
/// at establishment, for as many entries as the ledger has units that each
/// entry holds ([`AuthenticationAuthority::fixed_bytes`]), so none grows with
/// activity: an operation holds an Authentication unit, an uncertain
/// mutation or established outcome a settlement unit, a throttle claim an
/// operation.
struct State {
    admitting: bool,
    throttle: LoginThrottle,
    operations: Vec<Operation>,
    pending: Vec<Pending>,
    deliveries: Vec<Delivery>,
    next_operation: u64,
    #[cfg(test)]
    observations: Vec<Observation>,
}

/// Capacity short operations keep free from credential work: credential
/// operations are admitted, and topped up, only while this much of each
/// dimension stays reservable by ordinary work beside them, so session
/// lookups, logouts and invalidation always find room (C2-D04). No value
/// is approved; fixtures choose theirs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Headroom {
    /// Of [`Resource::Authentication`].
    pub(crate) operations: Need,
    /// Of [`Resource::AuthenticationSettlement`].
    pub(crate) settlement: Need,
}

impl Headroom {
    pub(crate) fn keep(self) -> [(Resource, Need); 2] {
        [(Resource::Authentication, self.operations), (Resource::AuthenticationSettlement, self.settlement)]
    }
}

/// The authority's resource configuration: the ledger its three dimensions
/// belong to, the per-child process allowance reserved with every
/// computation, the fixed allowance of its one SQLite connection (page
/// cache, statements and schema, which SQLite allocates itself) and the
/// short-operation headroom. No production values are approved
/// (NAA-WP3-C1-R04): the ledger's provisional capacities give the three
/// dimensions none.
pub(crate) struct Allowances {
    pub(crate) ledger: Arc<Ledger>,
    pub(crate) process_bytes: u64,
    pub(crate) connection_bytes: u64,
    pub(crate) headroom: Headroom,
}

/// How settlement ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settlement {
    /// Children still unreaped at the deadline.
    pub(crate) unreaped: usize,
    /// Uncertain mutations whose outcome is not established.
    pub(crate) unresolved: usize,
    /// Established outcomes never delivered, discarded (tokens cleared).
    pub(crate) undelivered: usize,
    /// Accepted operations interrupted.
    pub(crate) interrupted: usize,
    /// The owner's standing failed: a connection may remain in its custody.
    pub(crate) standing_failed: bool,
}

impl Settlement {
    /// Whether nothing remains outstanding.
    pub(crate) fn complete(&self) -> bool {
        self.unreaped == 0 && self.unresolved == 0 && !self.standing_failed
    }
}

/// The surviving authentication authority: see the module documentation.
pub(crate) struct AuthenticationAuthority {
    /// `None` only once retained after an unsettled drop.
    installation: Option<Installation>,
    /// The installation and store identities opened at establishment.
    identity: Option<(Identity, Identity)>,
    program: Program,
    allowances: Allowances,
    lifetime: Rc<Lifetime>,
    interruption: Arc<Interruption>,
    clock: Clock,
    state: RefCell<State>,
    /// The authority's own standing need, reserved at establishment and
    /// held until release: its fixed tables, its holder's ([`establish_with`]
    /// `fixed`), the connection's allowance (page cache and fixed working
    /// state), and the stored authority's standing bytes
    /// ([`standing_bytes`]: one materialized copy, the open store's validated
    /// authority, opening and standing examination materializing one at a
    /// time, and the copies SQLite holds while a statement reads or writes
    /// it), grown when a validated reopening finds the authority larger.
    ///
    /// [`establish_with`]: AuthenticationAuthority::establish_with
    standing: RefCell<Reservation>,
    /// The bytes of `standing` that hold the materialized authority: the
    /// installation's opening limit.
    opening: Cell<u64>,
    /// What the authority's holder keeps reserved of the Authentication
    /// dimension for as long as the authority lives (the owner's queue,
    /// tables and the enclosing standing): unavoidable beside every
    /// operation, so counted when classifying a refusal, never charged
    /// again.
    holder: u64,
    /// The standing maintenance reservation (R3-F04): the session sweep's
    /// unit and bytes in both dimensions, reserved at establishment and held
    /// until release, so due cleanup never needs fresh admission. The
    /// settlement part is lent to an uncertain sweep's custody and returned
    /// when its reconciliation establishes its outcome.
    maintenance: RefCell<Maintenance>,
    /// Whether a credential the writer derived may be stored that the open
    /// store's validated authority does not show (a committed or uncertain
    /// password change or enablement since the store was opened).
    derived: Cell<bool>,
    /// Whether a service currently borrows the authority's connection.
    serving: Cell<bool>,
    /// What the latest examination of the open store established for the
    /// installation's allocation: read within the standing, never beside it.
    examined: Cell<Option<InstallationFacts>>,
    /// The admission order of this authority's revoking transitions and the
    /// acceptance of protected work (NAA-WP5-C, [`Gate`]).
    gate: Arc<Gate>,
}

/// See [`AuthenticationAuthority::maintenance`].
struct Maintenance {
    /// Held, never read: the sweep's Authentication unit and bytes.
    _operation: Reservation,
    /// `None` while an uncertain sweep's custody holds it.
    settlement: Option<Reservation>,
}

/// The establishment of an authority that did not complete: the
/// installation, unchanged, and why.
pub(crate) type NotEstablished = (Installation, ServiceError);

impl AuthenticationAuthority {
    /// Takes ownership of `installation`, whose established store must
    /// open, with the computation `program` and `allowances`. On failure
    /// the installation is returned unchanged.
    #[cfg(test)]
    pub(crate) fn establish(
        installation: Installation,
        program: Program,
        allowances: Allowances,
        clock: Clock,
    ) -> Result<AuthenticationAuthority, NotEstablished> {
        AuthenticationAuthority::establish_with(installation, program, allowances, clock, Arc::new(Interruption::default()), 0, 0)
    }

    /// [`AuthenticationAuthority::establish`] bound to `interruption` from its
    /// first connection on, its standing reservation including `fixed`
    /// bytes its holder asks it to reserve, beside `holder` bytes the holder
    /// already keeps reserved itself. Before anything of the stored
    /// authority is read, its size is established by SQLite from the record
    /// header and reserved with the standing need. Once opened, the
    /// installation must be able to operate normally within the configured
    /// envelope ([`AuthenticationAuthority::operable`]: its standing, a
    /// short operation, settlement, its smallest required credential
    /// operation and that operation's computation); one that cannot is
    /// refused as [`ServiceError::Unsupported`], distinct from damage, an
    /// invalid credential or a busy database, and nothing is discarded or
    /// disabled: the installation is handed back with its credentials,
    /// sessions and configuration as they were (C4-D03).
    pub(crate) fn establish_with(
        installation: Installation,
        program: Program,
        allowances: Allowances,
        clock: Clock,
        interruption: Arc<Interruption>,
        fixed: u64,
        holder: u64,
    ) -> Result<AuthenticationAuthority, NotEstablished> {
        let capacities = allowances.ledger.capacities();
        let operations = capacities.get(Resource::Authentication).total.count;
        let settlements = capacities.get(Resource::AuthenticationSettlement).total.count;
        let mut tables = State {
            admitting: true,
            throttle: LoginThrottle::new(Arc::clone(&clock)),
            operations: Vec::new(),
            pending: Vec::new(),
            deliveries: Vec::new(),
            next_operation: 1,
            #[cfg(test)]
            observations: Vec::with_capacity(OBSERVED),
        };
        let base = AuthenticationAuthority::fixed_bytes(operations, settlements)
            .saturating_add(fixed)
            .saturating_add(allowances.connection_bytes);
        let beside = [(Resource::Authentication, Need::new(0, holder))];
        let standing = match allowances.ledger.reserve_beside(Class::Ordinary, &[(Resource::Authentication, Need::new(0, base))], &[], &beside) {
            Ok(standing) => standing,
            Err(exhausted) => return Err((installation, establishing(exhausted))),
        };
        let beside = [(Resource::Authentication, Need::new(0, holder.saturating_add(base)))];
        let maintenance = allowances.ledger.reserve_beside(Class::Ordinary, &MAINTENANCE[..1], &[], &beside).and_then(|operation| {
            let settlement = allowances.ledger.reserve(Class::Ordinary, &MAINTENANCE[1..])?;
            Ok(Maintenance { _operation: operation, settlement: Some(settlement) })
        });
        let maintenance = match maintenance {
            Ok(maintenance) => maintenance,
            Err(exhausted) => return Err((installation, establishing(exhausted))),
        };
        let reserved = tables.operations.try_reserve_exact(operations).is_ok()
            && tables.pending.try_reserve_exact(settlements).is_ok()
            && tables.deliveries.try_reserve_exact(settlements).is_ok();
        if !reserved {
            return Err((installation, ServiceError::Capacity { resource: Resource::Authentication, never: true }));
        }
        tables.throttle = LoginThrottle::with_capacity(Arc::clone(&clock), operations);
        installation.bind_interruption(Some(Arc::clone(&interruption)));
        let gate = Arc::new(Gate::new(Arc::clone(&clock)));
        let mut authority = AuthenticationAuthority {
            installation: Some(installation),
            identity: None,
            program,
            allowances,
            lifetime: Rc::new(Lifetime),
            interruption,
            state: RefCell::new(tables),
            clock,
            standing: RefCell::new(standing),
            opening: Cell::new(0),
            holder,
            maintenance: RefCell::new(maintenance),
            derived: Cell::new(false),
            serving: Cell::new(false),
            examined: Cell::new(None),
            gate,
        };
        let opened = authority.sized(|installation| installation.open()).and_then(|store| {
            // Normal establishment requires normal operation (C4-D03): an
            // installation whose required operations cannot fit is refused,
            // its credentials, sessions and configuration untouched.
            let examined = authority.examine(&store).and_then(|operable| operable);
            let opened = store.opened_authority();
            let identity = (opened.installation, opened.store);
            // A failed closure is reported first: it leaves the connection
            // in the installation's custody.
            let closed = store.close().map(|()| identity).map_err(ServiceError::Storage);
            closed.and_then(|identity| examined.map(|()| identity))
        });
        match opened {
            Ok(identity) => {
                authority.identity = Some(identity);
                Ok(authority)
            }
            Err(error) => {
                let installation = authority.unbind().expect("held until established");
                Err((installation, error))
            }
        }
    }

    /// The bytes of the authority's fixed tables for `operations`
    /// Authentication units and `settlements` settlement units: what
    /// [`AuthenticationAuthority::establish_with`] allocates once.
    pub(crate) fn fixed_bytes(operations: usize, settlements: usize) -> u64 {
        let tables = operations * std::mem::size_of::<Operation>()
            + settlements * (std::mem::size_of::<Pending>() + std::mem::size_of::<Delivery>());
        (tables as u64)
            .saturating_add(LoginThrottle::standing_bytes(operations))
            .saturating_add(std::mem::size_of::<AuthenticationAuthority>() as u64)
            // The gate's allocation and its two reference counts.
            .saturating_add((std::mem::size_of::<Gate>() + 2 * std::mem::size_of::<usize>()) as u64)
    }

    /// The admission order shared with the acceptance of protected work.
    pub(crate) fn gate(&self) -> &Arc<Gate> {
        &self.gate
    }

    /// What the authority and its holder keep reserved for as long as it
    /// lives, beside any operation: in Authentication the holder's tables,
    /// the standing reservation and the maintenance unit; in
    /// AuthenticationSettlement the maintenance unit, held even while an
    /// uncertain sweep's custody has it. Counted when classifying a
    /// refusal, never charged again.
    fn beside(&self) -> [(Resource, Need); 2] {
        let standing = self.standing.borrow().holds(Resource::Authentication);
        [
            (Resource::Authentication, Need::new(standing.count, standing.bytes.saturating_add(self.holder)).plus(MAINTENANCE[0].1)),
            MAINTENANCE[1],
        ]
    }

    /// The Authentication bytes the authority and its holder keep standing,
    /// with the maintenance unit: what an owner classifies admission
    /// beside.
    pub(crate) fn standing_beside(&self) -> Need {
        self.beside()[0].1
    }

    /// Examines the opened `store`'s installation against the configured
    /// envelope: the outer result is whether it can be held and served at
    /// all ([`AuthenticationAuthority::envelope`] without credential work:
    /// recovery, settlement and revocation need only this); the inner one
    /// whether its required authentication operations fit as well
    /// ([`AuthenticationAuthority::operable`]): normal operation (C4-D03).
    fn examine(&self, store: &AuthenticationStore<'_>) -> Result<Result<(), ServiceError>, ServiceError> {
        let sizes = store.sizes().map_err(ServiceError::Storage)?;
        let (authority, session) = (sizes.authority_bytes(), issuable(sizes));
        self.envelope(authority, session, None)?;
        let opened = store.opened_authority();
        let credential = if opened.enabled { Credential::Stored(opened.password_hash.as_deref().unwrap_or_default()) } else { Credential::Disabled };
        self.examined.set(Some(InstallationFacts::examined(sizes, credential)));
        Ok(self.operable(authority, session, credential))
    }

    /// What the latest examination established for this installation's
    /// allocation ([`super::allocation::Allocation::calculate`]).
    pub(crate) fn examined(&self) -> Option<InstallationFacts> {
        self.examined.get()
    }

    /// Whether an authority of `authority` materialized bytes, sessions of
    /// at most `session` bytes and `credential` can operate normally within
    /// the configured envelope: what any service of it needs, the smallest
    /// credential operation it requires (a login while enabled, an
    /// enablement while disabled) and that operation's computation. What an
    /// installation must satisfy to be established or reopened for normal
    /// operation (C4-D03), and what an authority-changing operation's
    /// resulting authority must satisfy before it commits (C4-D02).
    pub(crate) fn operable(&self, authority: u64, session: u64, credential: Credential<'_>) -> Result<(), ServiceError> {
        self.envelope(authority, session, None)?;
        let smallest = match credential {
            Credential::Disabled => enable_bytes(0, Key::bound(&CredentialText::Absent, ""), 0, authority),
            Credential::Stored(_) | Credential::Writer => login_bytes(0, 0, Key::bound(&CredentialText::Absent, ""), 0, authority),
        };
        self.envelope(authority, session, Some(smallest.and_then(|bytes| total(&[bytes, OPERATION_BYTES])).unwrap_or(u64::MAX)))?;
        match credential {
            Credential::Stored(encoded) => self.computation_envelope(encoded),
            Credential::Writer => self.computation_envelope(computation::WRITER_SAMPLE),
            Credential::Disabled => {
                let child = Request::Derive { password: &[] }.child_need().total();
                self.fits_envelope(Resource::CredentialComputations, &[Need::new(1, child.saturating_add(self.allowances.process_bytes))])
            }
        }
    }

    /// Whether `parts`, one dimension's complete unavoidable simultaneous
    /// demand, fits the ordinary share of its configured capacity: the
    /// installation's incompatibility otherwise. Capacities only: what is
    /// in use does not decide it.
    fn fits_envelope(&self, resource: Resource, parts: &[Need]) -> Result<(), ServiceError> {
        let capacity = self.allowances.ledger.capacities().get(resource);
        let limit = Need::new(
            capacity.total.count.saturating_sub(capacity.protected.count),
            capacity.total.bytes.saturating_sub(capacity.protected.bytes),
        );
        let demand = parts.iter().fold(Need::default(), |sum, part| sum.plus(*part));
        if demand.count <= limit.count && demand.bytes <= limit.bytes { Ok(()) } else { Err(ServiceError::Unsupported { resource }) }
    }

    /// Whether an authority of `authority` materialized bytes with sessions
    /// of at most `session` bytes can be served safely within the
    /// configured capacities, each dimension's complete unavoidable
    /// simultaneous demand within its ordinary share. Without `credential`,
    /// what any service of it needs: in Authentication the standing
    /// (holder, tables, connection, the materialized authority), the
    /// maintenance unit and the smallest short operation (a lookup: two
    /// authorities and two session rows); in AuthenticationSettlement the
    /// maintenance unit and one short mutation's settlement. An installation
    /// failing it is refused at establishment and reopening. With
    /// `credential`, the parent bytes of the smallest credential operation
    /// over this authority, which keeps the short-operation headroom free
    /// beside it. Larger inputs are classified per operation.
    pub(crate) fn envelope(&self, authority: u64, session: u64, credential: Option<u64>) -> Result<(), ServiceError> {
        let standing = self.standing.borrow().holds(Resource::Authentication);
        // Standing grown to the materialized authority if it is larger than
        // what the standing reservation holds for it.
        let growth = standing_bytes(authority.saturating_sub(self.opening.get()));
        let standing = Need::new(standing.count, standing.bytes.saturating_add(self.holder).saturating_add(growth)).plus(MAINTENANCE[0].1);
        let settlement = Need::new(1, settlement_bytes(authority, session));
        let (operation, headroom) = match credential {
            Some(parent) => (parent, self.allowances.headroom),
            None => (times(2, authority).saturating_add(times(2, session)).saturating_add(OPERATION_BYTES), Headroom::default()),
        };
        self.fits_envelope(Resource::Authentication, &[standing, Need::new(1, operation), headroom.operations])?;
        self.fits_envelope(Resource::AuthenticationSettlement, &[MAINTENANCE[1].1, settlement, headroom.settlement])
    }

    /// Whether the computation verifying the stored credential `encoded`
    /// can ever run: what its child needs at the least (an empty password:
    /// the request, the decoded salt and key, the KDF working set, output
    /// and responses) and the per-child process allowance within the
    /// computation capacity. A credential failing it is the installation's
    /// incompatibility.
    fn computation_envelope(&self, encoded: &str) -> Result<(), ServiceError> {
        if !computation::derivable(encoded) {
            return Ok(());
        }
        let child = Request::Verify { password: &[], encoded }.child_need().total();
        self.fits_envelope(Resource::CredentialComputations, &[Need::new(1, child.saturating_add(self.allowances.process_bytes))])
    }

    /// Runs `open`, an installation operation that validates the stored
    /// authority, with the installation's opening limit at what `standing`
    /// holds for it. An authority found larger is unread; `standing` grows
    /// to it, without waiting, and `open` runs once more. A growth the
    /// ledger refuses is a resource limit, never damage.
    fn sized<'s, T>(&'s self, open: impl Fn(&'s Installation) -> Result<T, AuthError>) -> Result<T, ServiceError> {
        let installation = self.installation();
        let mut grown = false;
        loop {
            installation.limit_opening(Some(self.opening.get()));
            match open(installation) {
                Err(AuthError::Oversized { bytes }) if !grown => {
                    let more = standing_bytes(bytes.saturating_sub(self.opening.get()));
                    // Classified beside the whole standing: an authority that
                    // can never be held there is this installation's
                    // incompatibility, not a busy refusal; growth refused
                    // only by releasable occupancy is in use. Standing is
                    // not credential work, so it keeps no headroom; what
                    // credential work needs beside it is classified per
                    // operation (`envelope` with credential work).
                    let extra = self
                        .allowances
                        .ledger
                        .reserve_beside(Class::Ordinary, &[(Resource::Authentication, Need::new(0, more))], &[], &self.beside())
                        .map_err(establishing)?;
                    if let Err(extra) = self.standing.borrow_mut().merge(extra) {
                        drop(extra);
                        return Err(ServiceError::Unsupported { resource: Resource::Authentication });
                    }
                    self.opening.set(bytes);
                    grown = true;
                }
                Err(AuthError::Oversized { .. }) => {
                    return Err(ServiceError::Capacity { resource: Resource::Authentication, never: false });
                }
                other => return other.map_err(ServiceError::Storage),
            }
        }
    }

    /// Takes the installation back as it was handed over: unbound from the
    /// authority's interruption, its opening unlimited.
    fn unbind(&mut self) -> Option<Installation> {
        let installation = self.installation.take()?;
        installation.bind_interruption(None);
        installation.limit_opening(None);
        Some(installation)
    }

    fn installation(&self) -> &Installation {
        self.installation.as_ref().expect("the installation is held until the authority is released")
    }

    /// Takes what the authority its commitment may have produced, of
    /// `resulting` materialized bytes, needs beyond the opening limit from an
    /// authority-changing operation's entitlement into the standing, which
    /// then holds room for it (C4-D02); the rest of the entitlement is
    /// returned with the operation. Kept for as long as the authority lives,
    /// like the rest of the standing, so repeated changes never accumulate:
    /// the standing follows the largest authority, not the number of
    /// changes. The entitlement always holds enough: the resulting
    /// authority exceeds the stored one, which the opening limit holds, by
    /// at most the operation's growth.
    fn entitle(&self, op: &mut Operation, resulting: u64) {
        if op.growth > 0 {
            // Only a password change or an enablement grows the authority,
            // and both store a credential the writer derived.
            self.derived.set(true);
        }
        let opening = self.opening.get();
        if resulting <= opening {
            return;
        }
        match op.entitlement.split(Resource::Authentication, Need::new(0, standing_bytes(resulting - opening))) {
            Ok(needed) => {
                let merged = self.standing.borrow_mut().merge(needed);
                debug_assert!(merged.is_ok(), "the entitlement is an ordinary reservation of this ledger");
                if merged.is_ok() {
                    self.opening.set(resulting);
                }
            }
            // Not reached (see above); reopening would then grow the
            // standing as establishment does.
            Err(_) => debug_assert!(false, "an entitlement short of its own growth"),
        }
    }

    /// What the standing reservation holds of the Authentication dimension
    /// and of it the materialized authority's share.
    pub(crate) fn standing(&self) -> (Need, u64) {
        (self.standing.borrow().holds(Resource::Authentication), self.opening.get())
    }

    /// The capacities of the authority's tables, which never grow.
    #[cfg(test)]
    pub(crate) fn table_capacities(&self) -> [usize; 5] {
        let state = self.state.borrow();
        [state.operations.capacity(), state.pending.capacity(), state.deliveries.capacity(), state.throttle.capacities().0, state.throttle.capacities().1]
    }

    /// Refuses new operations; accepted operations may still complete.
    pub(crate) fn close_admission(&self) {
        self.state.borrow_mut().admitting = false;
    }

    /// Throttle records now (`size`).
    pub(crate) fn throttle_size(&self) -> usize {
        self.state.borrow_mut().throttle.size()
    }

    /// Accepted operations not yet settled.
    pub(crate) fn outstanding(&self) -> usize {
        self.state.borrow().operations.len()
    }

    /// Children in custody.
    pub(crate) fn children(&self) -> usize {
        self.state
            .borrow()
            .operations
            .iter()
            .filter(|op| matches!(op.stage, Stage::Computing { .. } | Stage::Interrupting { .. }))
            .count()
    }

    pub(crate) fn throttle_claims(&self) -> usize {
        self.state.borrow().throttle.claims()
    }

    #[cfg(test)]
    pub(crate) fn observations(&self) -> Vec<Observation> {
        self.state.borrow().observations.clone()
    }

    /// Gives up the outcome of the uncertain mutation `uncertain` names: its
    /// caller can no longer receive it (an undeliverable answer). The
    /// mutation stays in custody and is reconciled as before, but no outcome
    /// is kept for delivery; an outcome already established for it is
    /// discarded at once. Nothing it committed is reversed.
    pub(crate) fn abandon(&self, uncertain: Uncertain) {
        let mut state = self.state.borrow_mut();
        if let Some(pending) = state.pending.iter_mut().find(|p| Rc::ptr_eq(&p.identity, &uncertain.identity)) {
            pending.handed = false;
        } else if let Some(index) = state.deliveries.iter().position(|d| Rc::ptr_eq(&d.identity, &uncertain.identity)) {
            drop(state.deliveries.swap_remove(index));
        }
    }

    pub(crate) fn ledger(&self) -> &Arc<Ledger> {
        &self.allowances.ledger
    }

    /// Sets the instant lock waits end at, as settlement does; an earlier
    /// one already set stays. The authentication owner sets the session's
    /// drain end when retirement begins.
    pub(crate) fn interrupt_at(&self, deadline: Instant) {
        self.interruption.interrupt_at(deadline);
    }

    /// Custody retained past a settlement that did not complete: closes
    /// admission, interrupts every accepted operation and reaps what has
    /// ended, without blocking and without opening the store (nothing is
    /// attempted on storage once the retirement deadline has passed).
    /// Reports what is still outstanding; release still requires
    /// [`AuthenticationAuthority::release`], which establishes standing.
    pub(crate) fn reap(&mut self) -> Settlement {
        {
            let mut state = self.state.borrow_mut();
            state.admitting = false;
            for op in &mut state.operations {
                op.abandoned = true;
            }
        }
        self.sweep();
        let unreaped = self.children();
        let state = self.state.borrow();
        Settlement { unreaped, unresolved: state.pending.len(), undelivered: state.deliveries.len(), ..Settlement::default() }
    }

    /// Interrupts every abandoned operation and reaps what has ended,
    /// without blocking; returns the children still in custody.
    pub(crate) fn interrupt_abandoned(&self) -> usize {
        self.sweep();
        self.children()
    }

    /// Uncertain mutations in custody.
    pub(crate) fn uncertain(&self) -> usize {
        self.state.borrow().pending.len()
    }

    /// Interrupts every abandoned operation and reaps what has ended,
    /// without blocking.
    fn sweep(&self) {
        let mut state = self.state.borrow_mut();
        #[cfg(test)]
        let State { operations, throttle, observations, .. } = &mut *state;
        #[cfg(not(test))]
        let State { operations, throttle, .. } = &mut *state;
        operations.retain_mut(|op| {
            if !op.abandoned {
                return true;
            }
            interrupt(op);
            let Stage::Interrupting { job, .. } = &mut op.stage else {
                // Nothing in custody: settled at once.
                if let Some(key) = op.claim.take() {
                    throttle.abandon(&key, op.id);
                }
                return false;
            };
            match job.advance() {
                Step::Running => true,
                Step::Settled(_settled) => {
                    #[cfg(test)]
                    record(observations, Observation { child_bytes: 0, reaped: _settled.reaped, elapsed: _settled.elapsed });
                    if let Some(key) = op.claim.take() {
                        throttle.abandon(&key, op.id);
                    }
                    false
                }
            }
        });
    }

    /// Settles every obligation it can by `deadline` (RET-01), without
    /// consuming the authority: closes admission, ends lock waits at the
    /// deadline, interrupts every accepted operation's computation (pure
    /// work, nothing issued: it settles as interrupted), reconciles
    /// uncertain mutations, reaps children until the deadline, discards
    /// undelivered results and confirms through the owner's standing that
    /// no connection remains. What is still outstanding is reported; the
    /// authority stays owning it, and is not releasable, until a later
    /// settlement completes.
    pub(crate) fn settle(&mut self, deadline: Instant) -> Settlement {
        self.interruption.interrupt_at(deadline);
        let mut report = Settlement::default();
        {
            let mut state = self.state.borrow_mut();
            state.admitting = false;
            for op in &mut state.operations {
                if !op.abandoned {
                    op.abandoned = true;
                    report.interrupted += 1;
                }
            }
        }
        if !self.state.borrow().pending.is_empty() {
            // Reconciliation through a store of its own: no service borrows
            // the authority now (settlement borrows it mutably).
            match AuthenticationService::open(self, Settings::default()) {
                Ok(mut service) => {
                    let _ = service.reconcile_all();
                    service.close_store();
                }
                Err(_) => {}
            }
        }
        loop {
            self.sweep();
            let children = self.children();
            if children == 0 || Instant::now() >= deadline {
                report.unreaped = children;
                break;
            }
            std::thread::sleep(Duration::from_millis(1).min(deadline.saturating_duration_since(Instant::now())));
        }
        {
            let mut state = self.state.borrow_mut();
            report.undelivered = state.deliveries.len();
            // Cleared on release: tokens are `SecretText`, completions own
            // their secrets.
            state.deliveries.clear();
            report.unresolved = state.pending.len();
        }
        report.standing_failed = self.sized(Installation::standing).is_err();
        report
    }

    /// Releases the installation once nothing is outstanding: admission
    /// closed, no operation, child, uncertain mutation or undelivered
    /// result, and no connection in the owner's custody (its standing is
    /// established again here). Otherwise the authority is returned,
    /// still owning everything.
    pub(crate) fn release(mut self) -> Result<Installation, AuthenticationAuthority> {
        let releasable = {
            let state = self.state.borrow();
            !state.admitting && state.operations.is_empty() && state.pending.is_empty() && state.deliveries.is_empty()
        };
        if !releasable || self.sized(Installation::standing).is_err() {
            return Err(self);
        }
        Ok(self.unbind().expect("held until released"))
    }

}

/// Moves an abandoned operation to interruption: kills its child if it has
/// one, drops everything else it holds.
fn interrupt(op: &mut Operation) {
    let stage = std::mem::replace(&mut op.stage, Stage::Ready(Work::Enable { username: String::new(), password: CredentialText::Absent }));
    op.stage = match stage {
        Stage::Computing { mut job, computation, .. } => {
            job.interrupt();
            Stage::Interrupting { job, computation }
        }
        Stage::Interrupting { mut job, computation } => {
            if !job.interrupted() {
                job.interrupt();
            }
            Stage::Interrupting { job, computation }
        }
        other => other,
    };
}

impl Drop for AuthenticationAuthority {
    /// A residual, never a settlement, and never reached by the
    /// authentication owner ([`super::owner`]), which keeps an authority
    /// whose settlement did not complete on its own thread, still owning
    /// everything, and drops one only after [`AuthenticationAuthority::release`]
    /// took its installation. Only a holder that abandons an unreleased
    /// authority reaches this: every accepted operation is interrupted, its
    /// child killed and reaped if it has already ended; uncertain mutations,
    /// undelivered results (tokens cleared) and throttle state are
    /// discarded and their reservations returned, so their outcome is
    /// established again only from durable state by a later authority. If
    /// any child remains unreaped, its custody ends as a zombie this process
    /// never reaps, and the installation, and with it the installation
    /// exclusion, is kept for the rest of the process rather than released
    /// while a child it launched may still run.
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        for op in &mut state.operations {
            op.abandoned = true;
            interrupt(op);
        }
        let mut unreaped = false;
        for op in &mut state.operations {
            if let Stage::Interrupting { job, .. } = &mut op.stage
                && matches!(job.advance(), Step::Running)
            {
                unreaped = true;
            }
        }
        if unreaped {
            std::mem::forget(self.installation.take());
        }
    }
}

impl fmt::Debug for AuthenticationAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticationAuthority").field("program", &self.program).finish_non_exhaustive()
    }
}

/// A caller's handle to an accepted operation. Dropping it abandons the
/// operation: the authority interrupts and settles it.
pub(crate) struct Accepted<'h> {
    authority: &'h AuthenticationAuthority,
    operation: u64,
}

impl Accepted<'_> {
    /// Abandons the operation explicitly (as dropping the handle does).
    pub(crate) fn abandon(self) {}
}

impl Drop for Accepted<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.authority.state.try_borrow_mut()
            && let Some(op) = state.operations.iter_mut().find(|op| op.id == self.operation)
        {
            op.abandoned = true;
        }
    }
}

impl fmt::Debug for Accepted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accepted").field("operation", &self.operation).finish()
    }
}

/// What beginning an operation produced.
#[derive(Debug)]
pub(crate) enum Begun<'h> {
    Accepted(Accepted<'h>),
    Done(Completion),
}

/// What polling an accepted operation found.
#[derive(Debug)]
pub(crate) enum Poll {
    Pending,
    Ready(Completion),
}

/// Where driving an operation left it.
enum Next {
    Pending(Operation),
    Terminal(Operation, Result<Completion, ServiceError>),
}

/// The authority's subordinate interface: borrows the authority and owns
/// its one private connection.
pub(crate) struct AuthenticationService<'h> {
    authority: &'h AuthenticationAuthority,
    /// `None` while the connection is closed for reopening.
    store: Option<AuthenticationStore<'h>>,
    /// The store must be established again before further use.
    reopen: bool,
    /// Whether the installation, as last examined at reopening, can operate
    /// normally (C4-D03): credential operations and session resolution are
    /// refused with this incompatibility otherwise, while recovery,
    /// reconciliation, delivery, maintenance and revocation stay available.
    operational: Result<(), ServiceError>,
    settings: Settings,
    /// When the next sweep is due: advanced only once a sweep's removal is
    /// established.
    next_cleanup_at: i64,
    /// A due sweep failed since the last command: it is attempted again at
    /// the next command, not on every pass of the owner's driving.
    maintenance_failed: bool,
    /// The admitted input reservation of the next operation, if any
    /// ([`AuthenticationService::admit_input`]).
    input: Option<Reservation>,
    /// Whether settled operations' reservations pass to
    /// [`AuthenticationService::take_output`] with their results instead of
    /// being returned at once.
    retaining: bool,
    /// The reservations of results produced and not yet taken.
    output: Option<Reservation>,
}

pub(super) fn request_bound(units: &[u64], encoded: u64) -> u64 {
    // Magic, the remaining length, kind, a length per field and the fields
    // themselves. Saturating: a bound too large to count never fits.
    units.iter().fold(21u64.saturating_add(encoded), |sum, n| sum.saturating_add(8).saturating_add(*n))
}

/// The settlement bytes of a mutation over an authority of `authority` bytes
/// and sessions of at most `session` bytes: its pre- and post-state, the
/// issued or removed row, and what its reconciliation reads (the current
/// authority and one row), so neither completion nor reconciliation needs
/// fresh capacity.
pub(super) fn settlement_bytes(authority: u64, session: u64) -> u64 {
    times(4, authority).saturating_add(times(2, session.max(SESSION_ROW_BYTES)))
}

/// A login's parent bytes besides its operation record: the inputs as held
/// (`username` and `password` bytes, `password_units` UTF-16 units), its
/// throttle key's preparation (`key`), the snapshot and the authority read
/// at completion (two materialized authorities), the request (the units in
/// bytes and the stored credential, at most the authority's text) and the
/// response.
pub(super) fn login_bytes(username: u64, password: u64, key: u64, password_units: u64, authority: u64) -> Result<u64, ServiceError> {
    total(&[username, password, key, times(2, authority), request_bound(&[times(2, password_units)], authority), RESPONSE_MAX as u64])
}

/// An enablement's parent bytes besides its operation record: the inputs as
/// held (`inputs`: username, password and confirmation), the normalized
/// username bounded as a throttle key's (`key`), the snapshot, the resulting
/// authority and the authority read at completion (three materialized
/// authorities, old and new held at once), the request (`unit_bytes`, no
/// stored credential) and the response.
pub(super) fn enable_bytes(inputs: u64, key: u64, unit_bytes: u64, authority: u64) -> Result<u64, ServiceError> {
    total(&[inputs, key, times(3, authority), request_bound(&[unit_bytes], 0), RESPONSE_MAX as u64])
}

/// The credential an authority holds, for [`AuthenticationAuthority::operable`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Credential<'a> {
    /// Authentication is disabled: its required credential operation is an
    /// enablement, deriving at the writer's cost.
    Disabled,
    /// Enabled with this stored encoded credential.
    Stored(&'a str),
    /// Enabled with a credential the writer derives (C4-D02's result of an
    /// enablement or password change).
    Writer,
}

/// The largest session row that can exist under the authority of `sizes`
/// or any authority a transition makes of it: the largest stored, or one
/// issued (fixed fields of at most [`SESSION_ROW_BYTES`] characters,
/// materialized as [`store::Sizes::text_bytes`] counts them, and the
/// operator's name: the stored one, or a canonical username of at most
/// [`USERNAME_MAX`] characters, which only an enablement stores).
pub(super) fn issuable(sizes: Sizes) -> u64 {
    let ascii = |characters: u64| if sizes.utf16 { 3 * characters } else { characters };
    let operator = sizes.operator_bytes().max(ascii(USERNAME_MAX as u64));
    sizes.session_bytes().max(ascii(SESSION_ROW_BYTES).saturating_add(operator))
}

/// What a password change adds to the authority of `sizes`: the writer's
/// credential replaces the stored one, which is not subtracted (C4-D02).
pub(super) fn change_growth(sizes: Sizes) -> u64 {
    sizes.text_bytes(computation::WRITER_SAMPLE)
}

/// What an enablement adds to the authority of `sizes`: the canonical
/// username, the writer's credential and a session secret join it; a
/// replaced operator or credential is not subtracted (C4-D02).
pub(super) fn enable_growth(sizes: Sizes) -> u64 {
    let characters = (USERNAME_MAX + credentials::encoded_len() + 2 * secrets::SECRET_BYTES) as u64;
    if sizes.utf16 { 3 * characters } else { characters }
}

/// The copies of the authority's text SQLite itself may hold at once on the
/// authority's one connection, beside the page cache and fixed working state
/// of the connection allowance: the record assembled from its overflow
/// pages and the values bound or returned while a statement reads or writes
/// it. Measured at most about 3.6 copies beyond a small authority's
/// high-water (an invalidation over a 139,027-byte authority, NAA-WP3-C3);
/// four are counted.
const SQLITE_AUTHORITY_COPIES: u64 = 4;

/// The standing bytes of `authority` bytes of materialized authority text:
/// the one Rust copy the open store keeps and the copies SQLite may hold
/// while one statement at a time reads or writes it. One connection at a
/// time, one statement at a time, so these never multiply further.
pub(super) fn standing_bytes(authority: u64) -> u64 {
    times(1 + SQLITE_AUTHORITY_COPIES, authority)
}

/// A refusal at establishment or reopening: demand the configured envelope
/// can never hold is the installation's incompatibility; anything else is
/// releasable occupancy.
fn establishing(exhausted: Exhausted) -> ServiceError {
    if exhausted.never { ServiceError::Unsupported { resource: exhausted.resource } } else { capacity(exhausted) }
}

/// A demand that can never fit for one operation's inputs or result: that
/// operation's own resource limit, never the installation's
/// incompatibility, which normal establishment already excluded.
fn as_limit(error: ServiceError) -> ServiceError {
    match error {
        ServiceError::Unsupported { resource } => ServiceError::Capacity { resource, never: true },
        other => other,
    }
}

/// What [`AuthenticationService::reserve_operation`] reserved for one
/// operation before its acceptance.
struct Reserved {
    reservation: Reservation,
    settlement: Reservation,
    entitlement: Reservation,
    cover: Cover,
    growth: u64,
}

/// What the throttle key of `username` and `address` holds.
fn key_bytes(username: &CredentialText, address: &str) -> u64 {
    Key::bound(username, address)
}

/// A session row's bytes beyond the operator's name: its identifier, CSRF
/// secret and two timestamps, each well within this.
const SESSION_ROW_BYTES: u64 = 256;
/// The longest canonical username (`credentials::canonical_username`), in
/// ASCII characters: the most an enablement adds for its operator.
const USERNAME_MAX: usize = 64;
/// The parent's own working bookkeeping of one operation (its record lives
/// in the authority's fixed table).
pub(super) const OPERATION_BYTES: u64 = std::mem::size_of::<Operation>() as u64;
/// A session cleanup's working bytes: its cutoff text and its record.
const CLEANUP_BYTES: u64 = 64 + OPERATION_BYTES;
/// An uncertain sweep's settlement: its cutoff and what reconciliation
/// reads (one count).
const CLEANUP_SETTLEMENT_BYTES: u64 = 2 * SESSION_ROW_BYTES;
const NOTHING: [(Resource, Need); 2] =
    [(Resource::Authentication, Need::new(0, 0)), (Resource::AuthenticationSettlement, Need::new(0, 0))];
/// The standing maintenance reservation ([`AuthenticationAuthority::maintenance`]):
/// one sweep's unit and bytes in each dimension.
pub(super) const MAINTENANCE: [(Resource, Need); 2] = [
    (Resource::Authentication, Need::new(1, CLEANUP_BYTES)),
    (Resource::AuthenticationSettlement, Need::new(1, CLEANUP_SETTLEMENT_BYTES)),
];

impl<'h> AuthenticationService<'h> {
    /// Opens the authority's store. A failure leaves the authority as it
    /// was. Only one service serves an authority at a time.
    pub(crate) fn open(authority: &'h AuthenticationAuthority, settings: Settings) -> Result<Self, ServiceError> {
        if authority.serving.replace(true) {
            return Err(ServiceError::Storage(AuthError::Connected));
        }
        let mut service = AuthenticationService {
            authority,
            store: None,
            reopen: true,
            operational: Ok(()),
            settings,
            next_cleanup_at: 0,
            maintenance_failed: false,
            input: None,
            retaining: false,
            output: None,
        };
        service.reopen()?;
        Ok(service)
    }

    /// From now on, a settled operation's reservations are not returned at
    /// its settlement but pass with its result to
    /// [`AuthenticationService::take_output`], so the holder of a
    /// consequential result (an issued token, a resolved session) keeps the
    /// capacity that counts it until its receiver takes it over.
    pub(crate) fn retain_output(&mut self) {
        self.retaining = true;
    }

    /// The reservations of the results produced since the last call.
    pub(crate) fn take_output(&mut self) -> Option<Reservation> {
        self.output.take()
    }

    /// Keeps `reservation` with the result being produced when retaining,
    /// otherwise returns it now.
    fn hold(&mut self, reservation: Reservation) {
        if !self.retaining {
            return;
        }
        match &mut self.output {
            Some(output) => {
                // Every output reservation is an ordinary one of this
                // authority's ledger, so they always combine.
                let combined = output.merge(reservation);
                debug_assert!(combined.is_ok(), "an output reservation of another ledger or class");
            }
            None => self.output = Some(reservation),
        }
    }

    fn now(&self) -> i64 {
        (self.authority.clock)()
    }

    fn admit(&mut self) -> Result<(), ServiceError> {
        if !self.authority.state.borrow().admitting {
            return Err(ServiceError::AdmissionClosed);
        }
        self.maintenance_failed = false;
        self.authority.sweep();
        self.ensure_ready()
    }

    /// [`AuthenticationService::admit`] for normal operation: a credential
    /// operation or session resolution, refused while the installation
    /// cannot operate normally (C4-D03).
    fn admit_normal(&mut self) -> Result<(), ServiceError> {
        self.admit()?;
        self.operational.clone()
    }

    /// Reconciles every uncertain mutation and re-establishes a fenced
    /// store before any further use.
    fn ensure_ready(&mut self) -> Result<(), ServiceError> {
        if !self.authority.state.borrow().pending.is_empty() {
            self.reconcile_all()?;
        }
        if self.reopen || self.store.is_none() {
            self.reopen()?;
        }
        Ok(())
    }

    /// Closes the connection (checked; on failure it passes into the
    /// owner's custody), establishes the owner's standing and opens the same
    /// installation's store again. Every lock wait of both is bounded by the
    /// authority's retirement deadline from the connection's opening on
    /// ([`Installation::bind_interruption`]), and both read the authority
    /// only within the standing reservation, grown first if it grew.
    fn reopen(&mut self) -> Result<(), ServiceError> {
        self.reopen = true;
        if let Some(store) = self.store.take() {
            store.close().map_err(ServiceError::Storage)?;
        }
        match self.authority.sized(Installation::standing)? {
            Standing::Established { installation, store } if Some((installation, store)) == self.authority.identity => {}
            _ => return Err(ServiceError::Replaced),
        }
        let store = self.authority.sized(|installation| installation.open())?;
        // An authority that cannot be held within the envelope is the
        // installation's incompatibility: nothing is served, nothing stored
        // is changed. One that can be held but cannot operate normally is
        // kept open for recovery only (C4-D03).
        match self.authority.examine(&store) {
            Ok(operational) => {
                self.operational = operational;
                self.authority.derived.set(false);
            }
            Err(error) => {
                let _ = store.close();
                return Err(error);
            }
        }
        let opened = store.opened_authority();
        let same = Some((opened.installation, opened.store)) == self.authority.identity;
        self.store = Some(store);
        if !same {
            return Err(ServiceError::Replaced);
        }
        self.reopen = false;
        Ok(())
    }

    fn close_store(&mut self) {
        if let Some(store) = self.store.take() {
            let _ = store.close();
        }
    }

    fn transact<T>(&mut self, body: impl FnOnce(&Transaction<'_>) -> Result<T, AuthError>) -> Outcome<T> {
        let Some(store) = self.store.as_mut() else {
            return Outcome::RolledBack(AuthError::Fenced(super::Fence::Closure));
        };
        let outcome = store.transact(body);
        if matches!(outcome, Outcome::Uncertain(_) | Outcome::RolledBack(AuthError::Inconsistent | AuthError::Fenced(_))) {
            self.reopen = true;
        }
        outcome
    }

    /// A read-only transaction: its result, or a failure. An uncertain end
    /// of a transaction that wrote nothing has no effect to reconcile; the
    /// store is re-established before further use.
    fn read<T>(&mut self, body: impl FnOnce(&Transaction<'_>) -> Result<T, AuthError>) -> Result<T, ServiceError> {
        match self.transact(body) {
            Outcome::Committed(value) => Ok(value),
            Outcome::RolledBack(error) | Outcome::Uncertain(error) => Err(ServiceError::Storage(error)),
        }
    }

    /// The stored sizes (authority text, largest session row), read without
    /// materializing either ([`store::sizes`]).
    fn sizes(&mut self) -> Result<Sizes, ServiceError> {
        let store = self.store.as_ref().ok_or(ServiceError::Storage(AuthError::Fenced(super::Fence::Closure)))?;
        store.sizes().map_err(ServiceError::Storage)
    }

    fn reserve(&self, class: Class, needs: &[(Resource, Need)]) -> Result<Reservation, ServiceError> {
        self.authority.allowances.ledger.reserve(class, needs).map_err(capacity)
    }

    /// Reserves `needs` as ordinary work beside `own` (what the operation
    /// already holds and keeps) and the authority's standing, classified
    /// against that complete demand ([`Ledger::reserve_beside`]); credential
    /// work only while the short-operation headroom stays free beside it
    /// ([`Headroom`]).
    fn reserve_ordinary(&self, credential: bool, needs: &[(Resource, Need)], own: [(Resource, Need); 2]) -> Result<Reservation, ServiceError> {
        let none = [(Resource::Authentication, Need::default()); 2];
        let keep = if credential { self.authority.allowances.headroom.keep() } else { none };
        let [standing, maintenance] = self.authority.beside();
        let beside = [standing, maintenance, own[0], own[1]];
        self.authority.allowances.ledger.reserve_beside(Class::Ordinary, needs, &keep, &beside).map_err(capacity)
    }

    /// Reserves `needs` for credential work: only while the short-operation
    /// headroom stays free beside it ([`Headroom`]).
    fn reserve_credential(&self, needs: &[(Resource, Need)]) -> Result<Reservation, ServiceError> {
        self.reserve_ordinary(true, needs, NOTHING)
    }

    /// Hands the next operation the reservation its submitter made before
    /// materializing the inputs ([`super::owner`]): one Authentication unit
    /// and at least the inputs' bytes. The operation tops it up to its
    /// whole parent need instead of reserving a second unit; if it never
    /// reserves, [`AuthenticationService::take_input`] gives it back.
    pub(crate) fn admit_input(&mut self, input: Reservation) {
        self.input = Some(input);
    }

    /// What is left of an input reservation no operation took.
    pub(crate) fn take_input(&mut self) -> Option<Reservation> {
        self.input.take()
    }

    /// An operation's parent reservation of `bytes`: the admitted input's
    /// unit topped up by the bytes it lacks, or a new unit. Credential work
    /// reserves either only while the short-operation headroom stays free.
    /// `beside` is what the operation already holds of the Authentication
    /// dimension apart from its input, classified with it.
    fn reserve_parent(&mut self, bytes: u64, credential: bool, beside: Need) -> Result<Reservation, ServiceError> {
        let Some(mut input) = self.input.take() else {
            let needs = [(Resource::Authentication, Need::new(1, bytes))];
            return self.reserve_ordinary(credential, &needs, [(Resource::Authentication, beside), NOTHING[1]]);
        };
        let held = input.holds(Resource::Authentication);
        let needs = [(Resource::Authentication, Need::new(0, bytes.saturating_sub(held.bytes)))];
        // The top-up is classified beside the admitted input it joins: an
        // operation whose whole parent need can never fit is a resource
        // limit even when the missing bytes alone would.
        let extra = if input.class() == Class::Ordinary {
            self.reserve_ordinary(credential, &needs, [(Resource::Authentication, held.plus(beside)), NOTHING[1]])
        } else {
            self.reserve(input.class(), &needs)
        };
        match extra {
            Ok(extra) => match input.merge(extra) {
                Ok(()) => Ok(input),
                Err(_) => {
                    self.input = Some(input);
                    Err(ServiceError::Capacity { resource: Resource::Authentication, never: true })
                }
            },
            Err(error) => {
                self.input = Some(input);
                Err(error)
            }
        }
    }

    /// Reserves a short operation's working bytes: the authority's text
    /// twice (its read and a comparison copy), the largest session row
    /// twice and `extra`; with the sizes it was computed from. A short
    /// operation runs to its end within the call that reserved it, so
    /// nothing it reads can grow meanwhile.
    fn reserve_short(&mut self, extra: u64) -> Result<(Reservation, Sizes), ServiceError> {
        let sizes = self.sizes()?;
        let bytes = total(&[times(2, sizes.authority_bytes()), times(2, sizes.session_bytes()), extra, OPERATION_BYTES])?;
        Ok((self.reserve_parent(bytes, false, Need::default())?, sizes))
    }

    /// The growth every outstanding authority-changing operation may still
    /// commit.
    fn outstanding_growth(&self) -> u64 {
        self.authority.state.borrow().operations.iter().fold(0u64, |sum, op| sum.saturating_add(op.growth))
    }

    /// What an operation accepted now, itself adding at most `growth`, must
    /// hold room for (C4-D01): the stored authority grown by every
    /// outstanding transition's growth and its own, and the largest session
    /// row stored or issuable under such an authority. Transitions apply one
    /// at a time and each at most once, so no authority beyond this sum can
    /// exist while it is outstanding.
    fn cover(&self, sizes: Sizes, growth: u64) -> Cover {
        let pending = self.outstanding_growth().saturating_add(growth);
        Cover { authority: sizes.authority_bytes().saturating_add(pending), session: issuable(sizes) }
    }

    /// The parent and settlement bytes that raising every outstanding
    /// operation that has not read its snapshot by `growth` needs: what a
    /// transition reserves for them before it is accepted.
    fn top_up_demand(&self, growth: u64) -> (u64, u64) {
        if growth == 0 {
            return (0, 0);
        }
        let state = self.authority.state.borrow();
        state.operations.iter().filter(|op| op.unread()).fold((0u64, 0u64), |(parent, settlement), op| {
            let (more, settled) = op.top_up(growth);
            (parent.saturating_add(more), settlement.saturating_add(settled))
        })
    }

    /// Hands the top-ups reserved in `parent` and `settlement` to every
    /// outstanding operation that has not read its snapshot, raising its
    /// cover by `growth`. The amounts are those [`Self::top_up_demand`]
    /// computed for the same operations: nothing ran in between.
    fn top_up(&self, growth: u64, parent: &mut Reservation, settlement: &mut Reservation) {
        if growth == 0 {
            return;
        }
        let mut state = self.authority.state.borrow_mut();
        for op in state.operations.iter_mut().filter(|op| op.unread()) {
            let (more, settled) = op.top_up(growth);
            let more = parent.split(Resource::Authentication, Need::new(0, more)).expect("reserved for it");
            let settled = settlement.split(Resource::AuthenticationSettlement, Need::new(0, settled)).expect("reserved for it");
            let combined = op.covering.merge(more).and_then(|()| op.settlement.merge(settled));
            debug_assert!(combined.is_ok(), "top-ups are ordinary reservations of this ledger");
            op.covered = op.raised(growth);
        }
    }

    /// Records an uncertain mutation in the authority's custody under a new
    /// private identity, and returns its ticket.
    fn uncertain(
        &mut self,
        operation: u64,
        kind: MutationKind,
        expect: Expect,
        token: Option<IssuedSession>,
        claim: Option<Key>,
        settlement: Reservation,
        handed: bool,
    ) -> Uncertain {
        let identity = Rc::new(MutationIdentity { lifetime: Rc::clone(&self.authority.lifetime), operation, kind });
        self.authority.state.borrow_mut().pending.push(Pending {
            identity: Rc::clone(&identity),
            expect,
            token,
            claim,
            handed,
            settlement,
        });
        Uncertain { identity }
    }

    /// Reconciles every uncertain mutation: each one's postcondition in the
    /// reopened store. Established outcomes move to delivery; an unresolved
    /// one stays in custody and refuses every operation. Recovery: it needs
    /// only that the installation can be held, never that it can operate
    /// normally (C4-D03).
    fn reconcile_all(&mut self) -> Result<(), ServiceError> {
        self.reopen()?;
        loop {
            let Some(pending) = self.authority.state.borrow_mut().pending.pop() else {
                // Every uncertain transition's outcome is established.
                self.authority.gate.reconciled();
                return Ok(());
            };
            let observed = self.read(|tx| observe(tx, &pending.expect));
            let disposition = match observed {
                Ok(disposition) => disposition,
                Err(error) => {
                    self.authority.state.borrow_mut().pending.push(pending);
                    return Err(error);
                }
            };
            if disposition == Disposition::Unresolved {
                self.authority.state.borrow_mut().pending.push(pending);
                return Err(ServiceError::Unresolved);
            }
            let Pending { identity, token, claim, handed, settlement, .. } = pending;
            if identity.kind == MutationKind::Cleanup {
                // The sweep's outcome is established: its settlement returns
                // to the standing maintenance reservation, and only an
                // applied removal advances the schedule.
                self.authority.maintenance.borrow_mut().settlement = Some(settlement);
                if disposition == Disposition::Applied {
                    self.next_cleanup_at = self.now().saturating_add(CLEANUP_INTERVAL_MS);
                }
                continue;
            }
            let mut state = self.authority.state.borrow_mut();
            if let Some(key) = claim {
                if disposition == Disposition::Applied {
                    state.throttle.succeed(&key, identity.operation);
                } else {
                    state.throttle.abandon(&key, identity.operation);
                }
            }
            if handed {
                let resolution = match disposition {
                    Disposition::Applied => Resolution::Applied(match (identity.kind, token) {
                        (MutationKind::Issuance, Some(issued)) => Completion::SessionIssued(issued),
                        (MutationKind::Logout, _) => Completion::LoggedOut(true),
                        (MutationKind::Invalidation, _) => Completion::Invalidated,
                        (MutationKind::PasswordChange, _) => Completion::PasswordChanged,
                        (MutationKind::Enablement, _) => Completion::Enabled,
                        (MutationKind::Disablement, _) => Completion::Disabled,
                        (_, _) => Completion::Applied,
                    }),
                    _ => Resolution::NotApplied,
                };
                state.deliveries.push(Delivery { identity, resolution: Some(resolution), settlement });
            }
        }
    }

    /// The outcome of the uncertain mutation `uncertain` names: reconciling
    /// first if it is still in custody. An established outcome is delivered
    /// once (an issued token with it); asking again after delivery is
    /// refused as settled. An unresolved one is reported as such and stays
    /// in custody.
    pub(crate) fn resolve(&mut self, uncertain: &Uncertain) -> Result<Resolution, ServiceError> {
        if !Rc::ptr_eq(&uncertain.identity.lifetime, &self.authority.lifetime) {
            return Err(ServiceError::Foreign);
        }
        let in_custody = self.authority.state.borrow().pending.iter().any(|p| Rc::ptr_eq(&p.identity, &uncertain.identity));
        if in_custody {
            match self.reconcile_all() {
                Ok(()) => {}
                Err(ServiceError::Unresolved) => {
                    let still = self.authority.state.borrow().pending.iter().any(|p| Rc::ptr_eq(&p.identity, &uncertain.identity));
                    if still {
                        return Ok(Resolution::Unresolved);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let mut state = self.authority.state.borrow_mut();
        let Some(index) = state.deliveries.iter().position(|d| Rc::ptr_eq(&d.identity, &uncertain.identity)) else {
            return Err(ServiceError::Settled);
        };
        let Delivery { resolution, settlement, .. } = state.deliveries.swap_remove(index);
        drop(state);
        // Its settlement capacity travels with the delivered outcome (an
        // issued token among it) until its receiver takes it over.
        self.hold(settlement);
        Ok(resolution.expect("a delivery holds its resolution until delivered"))
    }

    /// Sweeps expired sessions if due, within the authority's standing
    /// maintenance reservation only: it never needs fresh admission, so it
    /// runs whatever ordinary work occupies. Its failure is never reported
    /// to a caller and expiry never depends on it. The schedule advances only
    /// once the removal is established (committed here, or reconciled as
    /// applied); an attempt that could not establish it leaves the sweep due,
    /// to be attempted again at the next command.
    pub(crate) fn maintain(&mut self) -> Maintained {
        let now = self.now();
        if now < self.next_cleanup_at {
            return Maintained::NotDue;
        }
        if self.maintenance_failed {
            return Maintained::Deferred;
        }
        let attempted = self.sweep_sessions();
        self.maintenance_failed = matches!(attempted, Maintained::Failed);
        attempted
    }

    fn sweep_sessions(&mut self) -> Maintained {
        // An earlier uncertain sweep is reconciled here first: its
        // settlement then returns to the maintenance reservation.
        if self.ensure_ready().is_err() {
            return Maintained::Failed;
        }
        let Some(settlement) = self.authority.maintenance.borrow_mut().settlement.take() else {
            // Still lent to an unreconciled sweep (ensure_ready refuses
            // while one remains, so not reached in practice).
            return Maintained::Failed;
        };
        let clock = Arc::clone(&self.authority.clock);
        let mut used = None;
        let outcome = self.transact(|tx| {
            #[cfg(test)]
            if super::service_tests::fault::take(super::service_tests::fault::Fault::CleanupFails) {
                return Err(AuthError::Simulated);
            }
            // The cutoff is the transaction's own time.
            let Some(cutoff) = iso_timestamp(clock()) else { return Ok(0) };
            let removed =
                tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [&cutoff]).map_err(|e| store::sqlite(Object::Database, e))?;
            used = Some(cutoff);
            #[cfg(test)]
            fail_point()?;
            Ok(removed)
        });
        match (outcome, used) {
            (Outcome::Committed(removed), Some(_)) => {
                self.authority.maintenance.borrow_mut().settlement = Some(settlement);
                self.next_cleanup_at = self.now().saturating_add(CLEANUP_INTERVAL_MS);
                Maintained::Swept(removed)
            }
            (Outcome::Uncertain(_), Some(cutoff)) => {
                // In custody under the maintenance settlement; reconciled
                // before any further use, which establishes the outcome.
                let _ = self.uncertain(0, MutationKind::Cleanup, Expect::Cleaned { cutoff }, None, None, settlement, false);
                Maintained::Uncertain
            }
            (_, _) => {
                self.authority.maintenance.borrow_mut().settlement = Some(settlement);
                Maintained::Failed
            }
        }
    }

    /// Reserves, before acceptance, everything a credential operation that
    /// holds room for `cover` needs to its end, keeping the short-operation
    /// headroom free: its settlement and parent bytes, both or neither (the
    /// installation already operates normally, so a refusal that can never
    /// be satisfied is this operation's own limit). An authority-changing
    /// operation that may add `growth` also reserves the standing its
    /// result needs (its entitlement, C4-D02) and what every outstanding
    /// operation that has not read its snapshot needs to hold room for that
    /// growth, handed to them only once everything is reserved (C4-D01): so
    /// admission never promises completion capacity it does not hold, and
    /// no accepted operation ever needs fresh admission for a later
    /// transition.
    fn reserve_operation(&mut self, parent_bytes: u64, cover: Cover, growth: u64) -> Result<Reserved, ServiceError> {
        let (parent_more, settlement_more) = self.top_up_demand(growth);
        let entitlement = standing_bytes(growth);
        // Settlement and the transition's extra first: a refusal of either
        // then leaves an admitted input whole.
        let own = total(&[settlement_bytes(cover.authority, cover.session), settlement_more])?;
        let mut settlement = self.reserve_credential(&[(Resource::AuthenticationSettlement, Need::new(1, own))])?;
        let parent = total(&[parent_bytes, OPERATION_BYTES])?;
        let mut extra = Reservation::empty(Class::Ordinary);
        let more = total(&[entitlement, parent_more])?;
        if more > 0 {
            let beside = [(Resource::Authentication, Need::new(1, parent)), (Resource::AuthenticationSettlement, settlement.holds(Resource::AuthenticationSettlement))];
            extra = self.reserve_ordinary(true, &[(Resource::Authentication, Need::new(0, more))], beside)?;
        }
        let reservation = self.reserve_parent(parent, true, extra.holds(Resource::Authentication))?;
        let mut handed = settlement.split(Resource::AuthenticationSettlement, Need::new(0, settlement_more)).map_err(|_| UNCOUNTABLE)?;
        self.top_up(growth, &mut extra, &mut handed);
        Ok(Reserved { reservation, settlement, entitlement: extra, cover, growth })
    }

    /// Whether the authority an authority-changing operation may produce,
    /// bounded by `cover` and holding `credential`, could operate normally
    /// (C4-D02), checked before acceptance: one that never could is never
    /// accepted. Rechecked with the actual result before it commits.
    fn transition_fits(&self, cover: Cover, credential: Credential<'_>) -> Result<(), ServiceError> {
        self.authority.operable(cover.authority, cover.session, credential).map_err(as_limit)
    }

    /// Whether the computation an operation will start, of at most `child`
    /// bytes, can ever run: within the computation capacity with the
    /// per-child process allowance. Checked before acceptance, so accepted
    /// work only ever waits for computation capacity in use. Refused as this
    /// operation's resource limit.
    fn computation_fits(&self, child: u64) -> Result<(), ServiceError> {
        let need = Need::new(1, child.saturating_add(self.authority.allowances.process_bytes));
        self.authority.fits_envelope(Resource::CredentialComputations, &[need]).map_err(as_limit)
    }

    /// For an operation that verifies the stored credential, `need` giving
    /// its computation's need for one encoded credential: the most it can
    /// need over any credential stored while it is outstanding (the one the
    /// store was opened with and, once one may be stored, one the writer
    /// derived: C4-D02's only change of a stored credential), and what it
    /// needs over one the writer derived.
    fn child_bounds(&self, need: impl Fn(&str) -> u64) -> (u64, u64) {
        // A disabled authority's stored credential is never verified: only
        // an enablement, which stores the writer's, makes one verifiable.
        let opened = self
            .store
            .as_ref()
            .map(AuthenticationStore::opened_authority)
            .filter(|opened| opened.enabled)
            .and_then(|opened| opened.password_hash.as_deref())
            .unwrap_or_default();
        let writer = need(computation::WRITER_SAMPLE);
        let possible = self.authority.derived.get() || self.outstanding_growth() > 0;
        (need(opened).max(if possible { writer } else { 0 }), writer)
    }

    /// Before a transition that stores a credential the writer derived is
    /// accepted: every outstanding operation that has not read its snapshot
    /// must still be able to compute over that credential (C4-D01).
    fn writer_fits_outstanding(&self) -> Result<(), ServiceError> {
        let most = self.authority.state.borrow().operations.iter().filter(|op| op.unread()).map(|op| op.writer_child).max();
        most.map_or(Ok(()), |child| self.computation_fits(child))
    }

    /// Registers an operation whose reservations were made before any of its
    /// working state was materialized, and drives it as far as it goes.
    fn accept(&mut self, work: Work, copies: u64, writer_child: u64, reserved: Reserved) -> Result<Begun<'h>, ServiceError> {
        let Reserved { reservation, settlement, entitlement, cover, growth } = reserved;
        let id = {
            let mut state = self.authority.state.borrow_mut();
            let id = state.next_operation;
            state.next_operation += 1;
            id
        };
        let stage = match work {
            work @ Work::Login { .. } => Stage::Claiming(work),
            work => Stage::Ready(work),
        };
        let op = Operation {
            id,
            stage,
            claim: None,
            covered: cover,
            copies,
            growth,
            writer_child,
            reservation,
            settlement,
            covering: Reservation::empty(Class::Ordinary),
            entitlement,
            abandoned: false,
        };
        match self.drive(op) {
            Next::Pending(op) => {
                self.authority.state.borrow_mut().operations.push(op);
                Ok(Begun::Accepted(Accepted { authority: self.authority, operation: id }))
            }
            Next::Terminal(op, result) => {
                self.finish(op);
                result.map(Begun::Done)
            }
        }
    }

    /// Settles a terminal operation: its claim, if it still holds one, is
    /// released without a record; its reservations pass with its result
    /// ([`AuthenticationService::retain_output`]) or are returned.
    fn finish(&mut self, mut op: Operation) {
        if let Some(key) = op.claim.take() {
            self.authority.state.borrow_mut().throttle.abandon(&key, op.id);
        }
        // Its top-ups and an unused entitlement are working capacity only:
        // returned here, never passed with the result.
        let Operation { reservation, settlement, .. } = op;
        self.hold(reservation);
        self.hold(settlement);
    }

    /// Advances `accepted` as far as it goes without blocking: its claim,
    /// preparation, child launch, communication, reaping and completion.
    pub(crate) fn poll(&mut self, accepted: &Accepted<'h>) -> Result<Poll, ServiceError> {
        if !std::ptr::eq(accepted.authority, self.authority) {
            return Err(ServiceError::Foreign);
        }
        self.authority.sweep();
        let op = {
            let mut state = self.authority.state.borrow_mut();
            let Some(index) = state.operations.iter().position(|op| op.id == accepted.operation) else {
                return Err(ServiceError::Settled);
            };
            state.operations.swap_remove(index)
        };
        match self.drive(op) {
            Next::Pending(op) => {
                self.authority.state.borrow_mut().operations.push(op);
                Ok(Poll::Pending)
            }
            Next::Terminal(op, result) => {
                self.finish(op);
                result.map(Poll::Ready)
            }
        }
    }

    /// Waits at most `timeout` for `accepted`'s child to become ready, or
    /// sleeps that long when it has none; never longer.
    pub(crate) fn wait(&self, accepted: &Accepted<'h>, timeout: Duration) {
        let state = self.authority.state.borrow();
        match state.operations.iter().find(|op| op.id == accepted.operation).map(|op| &op.stage) {
            Some(Stage::Computing { job, .. }) => job.wait_ready(timeout),
            _ => {
                drop(state);
                std::thread::sleep(timeout);
            }
        }
    }

    fn drive(&mut self, mut op: Operation) -> Next {
        loop {
            let stage = std::mem::replace(&mut op.stage, Stage::Ready(Work::Enable { username: String::new(), password: CredentialText::Absent }));
            match stage {
                Stage::Claiming(Work::Login { username, password, key }) => {
                    let claimed = self.authority.state.borrow_mut().throttle.claim(&key, op.id);
                    match claimed {
                        Claimed::Contended => {
                            op.stage = Stage::Claiming(Work::Login { username, password, key });
                            return Next::Pending(op);
                        }
                        Claimed::Held { limited: Some(retry_after_ms) } => {
                            op.claim = Some(key);
                            return Next::Terminal(op, Ok(Completion::Refused(Refusal::Throttled { retry_after_ms })));
                        }
                        Claimed::Held { limited: None } => {
                            op.claim = Some(key.clone());
                            op.stage = Stage::Ready(Work::Login { username, password, key });
                        }
                    }
                }
                Stage::Claiming(other) => op.stage = Stage::Ready(other),
                Stage::Ready(work) => match self.prepare(&mut op, work) {
                    Ok(stage) => op.stage = stage,
                    Err(result) => return Next::Terminal(op, result),
                },
                Stage::Prepared { snapshot, octets, facts, request, child_bytes } => {
                    // The child's complete demand: nothing else is held in
                    // this dimension beside it, so a need beyond the
                    // capacity is a resource limit of this operation.
                    let total = child_bytes.saturating_add(self.authority.allowances.process_bytes);
                    let computation = match self.reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, total))]) {
                        Ok(reservation) => reservation,
                        // Capacity in use: pending, holding no transaction,
                        // until another computation returns it.
                        Err(ServiceError::Capacity { never: false, .. }) => {
                            op.stage = Stage::Prepared { snapshot, octets, facts, request, child_bytes };
                            return Next::Pending(op);
                        }
                        // Beyond the capacity for these inputs, or for the
                        // stored credential whatever the inputs: the
                        // latter is the installation's incompatibility.
                        // Both were excluded before acceptance (the child
                        // bound and normal establishment), so this is only
                        // a defence against a bound that does not hold.
                        Err(error) => {
                            // Enablement derives only; it verifies nothing
                            // stored.
                            let verifies = !matches!(facts, Facts::Enable { .. });
                            let stored = snapshot.0.password_hash.as_deref().filter(|_| verifies).unwrap_or_default();
                            let error = self.authority.computation_envelope(stored).err().unwrap_or(error);
                            return Next::Terminal(op, Err(error));
                        }
                    };
                    match Job::start(&self.authority.program, request) {
                        Ok(job) => op.stage = Stage::Computing { snapshot, octets, facts, job, computation },
                        Err(error) => return Next::Terminal(op, Err(ServiceError::Computation(Failure::Launch(error)))),
                    }
                }
                Stage::Computing { snapshot, octets, facts, mut job, computation } => match job.advance() {
                    Step::Running => {
                        op.stage = Stage::Computing { snapshot, octets, facts, job, computation };
                        return Next::Pending(op);
                    }
                    Step::Settled(settled) => {
                        #[cfg(test)]
                        record(&mut self.authority.state.borrow_mut().observations, Observation {
                            child_bytes: computation.holds(Resource::CredentialComputations).bytes,
                            reaped: settled.reaped,
                            elapsed: settled.elapsed,
                        });
                        // Reaped: the child's reservation is returned now.
                        drop(computation);
                        drop(job);
                        let result = match settled.result {
                            Ok(answer) => self.complete(&mut op, snapshot, octets, facts, answer),
                            Err(failure) => Err(ServiceError::Computation(failure)),
                        };
                        return Next::Terminal(op, result);
                    }
                },
                stage @ Stage::Interrupting { .. } => {
                    op.stage = stage;
                    op.abandoned = true;
                    return Next::Pending(op);
                }
            }
        }
    }

    /// The operation's snapshot of the authority (and whether `session` is
    /// valid under it, at the transaction's own time), read in one
    /// transaction that first reads the stored sizes from the records'
    /// headers. The authority can change between acceptance and
    /// preparation, but only through transitions that raised this
    /// operation's cover, with its reservations, before they were accepted
    /// (C4-D01): what is materialized is always within what is reserved, and
    /// nothing is reserved here. Stored sizes beyond the cover can only be a
    /// store changed outside this authority: refused as replaced, nothing
    /// read. With the stored size the snapshot was read at.
    fn sized_snapshot(&mut self, op: &mut Operation, session: Option<&SessionRef>) -> Result<(Snapshot, u64, bool), ServiceError> {
        let covered = op.covered;
        let clock = Arc::clone(&self.authority.clock);
        let read = self.read(|tx| {
            let now = store::sizes(tx)?;
            if now.authority_bytes() > covered.authority || now.session_bytes() > covered.session {
                return Ok(None);
            }
            let current = store::read_authority(tx)?;
            let valid = match session {
                Some(session) => session_valid(tx, &current, session, clock())?,
                None => true,
            };
            Ok(Some((Snapshot(current), now.authority, valid)))
        })?;
        read.ok_or(ServiceError::Replaced)
    }

    /// A snapshot of the authority for a short mutation, read only within
    /// `limit` bytes, with the stored size it was read at.
    fn snapshot_within(&mut self, limit: u64) -> Result<(Snapshot, u64), ServiceError> {
        let read = self.read(|tx| {
            let octets = store::sizes(tx)?.authority;
            Ok(store::read_authority_within(tx, limit)?.map(|authority| (Snapshot(authority), octets)))
        })?;
        read.ok_or(ServiceError::Capacity { resource: Resource::Authentication, never: false })
    }

    /// Takes the operation's snapshot and prepares its computation: the
    /// next stage, or its terminal result. The snapshot is read within the
    /// operation's reservations, grown first if the authority grew since
    /// acceptance ([`AuthenticationService::sized_snapshot`]), so the
    /// request built from it fits what was reserved.
    fn prepare(&mut self, op: &mut Operation, work: Work) -> Result<Stage, Result<Completion, ServiceError>> {
        let (snapshot, octets, facts, request) = match work {
            Work::Login { username, password, key: _ } => {
                if username.units().is_none() || password.units().is_none() {
                    self.fail_claim(op);
                    return Err(Ok(Completion::Refused(Refusal::LoginFailed)));
                }
                let (snapshot, octets, _) = self.sized_snapshot(op, None).map_err(Err)?;
                let (Some(stored), Some(hash), true) =
                    (&snapshot.0.operator_username, &snapshot.0.password_hash, snapshot.0.enabled)
                else {
                    return Err(Ok(Completion::Refused(Refusal::AuthenticationDisabled)));
                };
                let username_matches = normalize_username(&username).iter().copied().eq(stored.encode_utf16());
                let password = password.units().unwrap_or(&[]);
                let request = Request::Verify { password, encoded: hash };
                if !computation::derivable(hash) {
                    // Nothing to derive: an unusable credential verifies
                    // nothing, as Node's never derives with it.
                    self.fail_claim(op);
                    return Err(Ok(Completion::Refused(Refusal::LoginFailed)));
                }
                let child = request.child_need().total();
                let encoded = request.encode();
                (snapshot, octets, Facts::Login { username_matches }, (encoded, child))
            }
            Work::Change { session, current, new, confirmation } => {
                let (snapshot, octets, valid) = self.sized_snapshot(op, Some(&session)).map_err(Err)?;
                if !snapshot.0.enabled {
                    return Err(Ok(Completion::Refused(Refusal::AuthenticationDisabled)));
                }
                if !valid {
                    return Err(Ok(Completion::Refused(Refusal::InitiatingSessionInvalid)));
                }
                let hash = snapshot.0.password_hash.as_deref().unwrap_or_default();
                let problems = new_password_problems(&new, &confirmation);
                drop(confirmation);
                let Some(current_units) = current.units() else {
                    return Err(Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect)));
                };
                if !computation::derivable(hash) {
                    return Err(Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect)));
                }
                let new_units = new.units().unwrap_or(&[]);
                // Invalid replacements are reported only after the current
                // password verified, so only verification runs for them.
                let request = if problems.is_empty() {
                    Request::Change { current: current_units, encoded: hash, new: new_units }
                } else {
                    Request::Verify { password: current_units, encoded: hash }
                };
                let child = request.child_need().total();
                let encoded = request.encode();
                (snapshot, octets, Facts::Change { session, problems }, (encoded, child))
            }
            Work::Enable { username, password } => {
                let (snapshot, octets, _) = self.sized_snapshot(op, None).map_err(Err)?;
                if snapshot.0.enabled {
                    return Err(Ok(Completion::Refused(Refusal::AlreadyEnabled)));
                }
                let request = Request::Derive { password: password.units().unwrap_or(&[]) };
                let child = request.child_need().total();
                let encoded = request.encode();
                (snapshot, octets, Facts::Enable { username }, (encoded, child))
            }
            Work::Disable { session, username, current } => {
                let (snapshot, octets, valid) = self.sized_snapshot(op, Some(&session)).map_err(Err)?;
                if !snapshot.0.enabled {
                    return Err(Ok(Completion::Refused(Refusal::AlreadyDisabled)));
                }
                if !valid {
                    return Err(Ok(Completion::Refused(Refusal::InitiatingSessionInvalid)));
                }
                let stored = snapshot.0.operator_username.as_deref().unwrap_or_default();
                let username_matches = normalize_username(&username).iter().copied().eq(stored.encode_utf16());
                let hash = snapshot.0.password_hash.as_deref().unwrap_or_default();
                let Some(current_units) = current.units() else {
                    return Err(Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect)));
                };
                if !computation::derivable(hash) {
                    return Err(Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect)));
                }
                let request = Request::Verify { password: current_units, encoded: hash };
                let child = request.child_need().total();
                let encoded = request.encode();
                (snapshot, octets, Facts::Disable { session, username_matches }, (encoded, child))
            }
        };
        let (request, child_bytes) = request;
        Ok(Stage::Prepared { snapshot, octets, facts, request, child_bytes })
    }

    /// Records a failure against the operation's claim, settling it.
    fn fail_claim(&mut self, op: &mut Operation) {
        if let Some(key) = op.claim.take() {
            self.authority.state.borrow_mut().throttle.fail(&key, op.id);
        }
    }

    /// Completes an operation whose computation answered, in one short
    /// transaction that commits only against the snapshot it verified.
    fn complete(&mut self, op: &mut Operation, snapshot: Snapshot, octets: u64, facts: Facts, answer: Answer) -> Result<Completion, ServiceError> {
        self.ensure_ready()?;
        match (facts, answer) {
            (Facts::Login { username_matches }, Answer::Verified(verified)) => {
                if !(username_matches && verified == Verified::Match) {
                    self.fail_claim(op);
                    return Ok(Completion::Refused(Refusal::LoginFailed));
                }
                self.issue(op, snapshot, octets)
            }
            (Facts::Change { problems, .. }, Answer::Verified(Verified::Match)) if !problems.is_empty() => {
                Ok(Completion::Refused(Refusal::InvalidNewCredentials { username_invalid: false, password: problems }))
            }
            (Facts::Change { .. }, Answer::Verified(_) | Answer::CurrentIncorrect) => {
                Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect))
            }
            (Facts::Change { session, .. }, Answer::Derived(hash)) => {
                let mut after = snapshot.0.clone();
                after.password_hash = Some(String::from(hash.as_str()));
                self.replace(op, MutationKind::PasswordChange, (snapshot, octets), after, Some(session))
            }
            (Facts::Enable { username }, Answer::Derived(hash)) => {
                let secret = secrets::session_secret().map_err(ServiceError::Random)?;
                let mut after = snapshot.0.clone();
                after.enabled = true;
                after.operator_username = Some(username);
                after.password_hash = Some(String::from(hash.as_str()));
                after.session_secret = Some(String::from(secret.expose()));
                self.replace(op, MutationKind::Enablement, (snapshot, octets), after, None)
            }
            (Facts::Disable { session, username_matches }, Answer::Verified(verified)) => {
                if !(username_matches && verified == Verified::Match) {
                    return Ok(Completion::Refused(Refusal::CurrentPasswordIncorrect));
                }
                let mut after = snapshot.0.clone();
                after.enabled = false;
                if let Some(secret) = &mut after.session_secret {
                    secret.zeroize();
                }
                after.session_secret = None;
                self.replace(op, MutationKind::Disablement, (snapshot, octets), after, Some(session))
            }
            _ => Err(ServiceError::Computation(Failure::Protocol)),
        }
    }

    /// Issues a session against `snapshot` (read at stored size `octets`),
    /// with fresh random material prepared before the transaction and its
    /// timestamps taken from the transaction's own time. The transaction
    /// reads the current authority only if its stored size is still the
    /// snapshot's (otherwise it was superseded), so it materializes nothing
    /// larger than what was reserved.
    fn issue(&mut self, op: &mut Operation, snapshot: Snapshot, octets: u64) -> Result<Completion, ServiceError> {
        let token = secrets::session_token().map_err(ServiceError::Random)?;
        let csrf = Zeroizing::new(String::from(secrets::csrf_secret().map_err(ServiceError::Random)?.expose()));
        let secret = snapshot.0.session_secret.as_deref().expect("an enabled authority has a session secret");
        let id = secrets::session_id(token.expose(), secret);
        let operator = snapshot.0.operator_username.clone().expect("an enabled authority has an operator");
        let generation = snapshot.0.generation;
        let lifetime = self.settings.lifetime_ms;
        let clock = Arc::clone(&self.authority.clock);
        let expected = snapshot.clone();
        let mut expires = None;
        let outcome = self.transact(|tx| {
            if store::sizes(tx)?.authority != octets || store::read_authority(tx)? != expected.0 {
                return Ok(Issue::Superseded);
            }
            let now = clock();
            let (Some(created_at), Some(expires_at)) = (iso_timestamp(now), now.checked_add(lifetime).and_then(iso_timestamp)) else {
                return Ok(Issue::Clock);
            };
            tx.execute(
                "INSERT INTO sessions (id, operator_username, csrf_secret, created_at, expires_at, generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, operator, csrf.as_str(), created_at, expires_at, generation],
            )
            .map_err(|e| store::sqlite(Object::Database, e))?;
            expires = Some(expires_at);
            #[cfg(test)]
            fail_point()?;
            Ok(Issue::Inserted)
        });
        let session = SessionRef { id: id.clone(), generation };
        match outcome {
            Outcome::Committed(Issue::Inserted) => {
                if let Some(key) = op.claim.take() {
                    self.authority.state.borrow_mut().throttle.succeed(&key, op.id);
                }
                let expires_at = expires.expect("set by the committed insertion");
                Ok(Completion::SessionIssued(IssuedSession { token, expires_at, session }))
            }
            Outcome::Committed(Issue::Superseded) => {
                self.fail_claim(op);
                Ok(Completion::Refused(Refusal::Superseded))
            }
            Outcome::Committed(Issue::Clock) => Err(ServiceError::Clock),
            Outcome::RolledBack(error) => Err(ServiceError::Storage(error)),
            Outcome::Uncertain(_) => {
                let expires_at = expires.unwrap_or_default();
                let issued = IssuedSession { token, expires_at, session };
                let expect = Expect::Issued { id, operator, csrf, generation, before: snapshot };
                let settlement = std::mem::replace(&mut op.settlement, Reservation::empty(Class::Ordinary));
                let claim = op.claim.take();
                Ok(Completion::Uncertain(self.uncertain(op.id, MutationKind::Issuance, expect, Some(issued), claim, settlement, true)))
            }
        }
    }

    /// Replaces the authority `before` with `after` (its generation
    /// advanced, checked) and invalidates every session, atomically, only
    /// while the authority still equals `before` and, when given, the
    /// initiating session is still valid at the transaction's own time.
    fn replace(
        &mut self,
        op: &mut Operation,
        kind: MutationKind,
        (before, octets): (Snapshot, u64),
        after: Authority,
        initiating: Option<SessionRef>,
    ) -> Result<Completion, ServiceError> {
        let mut after = Snapshot(after);
        let Some(generation) = before.0.generation.checked_add(1) else {
            return Ok(Completion::Refused(Refusal::GenerationExhausted));
        };
        after.0.generation = generation;
        // An invalidation changes no stored size.
        let mut resulting = 0;
        if kind != MutationKind::Invalidation {
            // C4-D02, before anything is written: the resulting authority as
            // stored must be within what the operation reserved for it, and
            // must be able to operate normally within the configured
            // envelope with its standing grown (its entitlement) and the
            // credential it now holds verified. Otherwise the durable
            // authority is kept and the refusal is this operation's limit.
            let sizes = self.sizes()?;
            let fields = |a: &Authority| {
                [&a.operator_username, &a.password_hash, &a.session_secret]
                    .into_iter()
                    .fold(0u64, |sum, text| sum.saturating_add(text.as_deref().map_or(0, |text| sizes.text_bytes(text))))
            };
            let stored = Sizes { authority: octets, ..sizes }.authority_bytes();
            resulting = stored.saturating_add(fields(&after.0)).saturating_sub(fields(&before.0));
            if resulting > op.covered.authority {
                return Err(ServiceError::Capacity { resource: Resource::Authentication, never: true });
            }
            let credential = if after.0.enabled { Credential::Writer } else { Credential::Disabled };
            self.authority.operable(resulting, op.covered.session, credential).map_err(as_limit)?;
        }
        let clock = Arc::clone(&self.authority.clock);
        let (expected, target) = (&before, &after);
        // Every one of these kinds revokes authority: ordered against the
        // acceptance of protected work (NAA-WP5-C).
        let gate = Arc::clone(&self.authority.gate);
        let transition = gate.transition();
        let outcome = self.transact(|tx| {
            // A different stored size is a different authority: superseded,
            // and nothing larger than reserved is read.
            if store::sizes(tx)?.authority != octets {
                return Ok(Some(Refusal::Superseded));
            }
            let current = store::read_authority(tx)?;
            if current != expected.0 {
                return Ok(Some(if kind == MutationKind::Enablement && current.enabled {
                    Refusal::AlreadyEnabled
                } else {
                    Refusal::Superseded
                }));
            }
            if let Some(session) = &initiating
                && !session_valid(tx, &current, session, clock())?
            {
                return Ok(Some(Refusal::InitiatingSessionInvalid));
            }
            write_authority(tx, &target.0)?;
            Ok(None)
        });
        match &outcome {
            Outcome::Committed(None) => transition.applied(),
            Outcome::Uncertain(_) => transition.uncertain(),
            Outcome::Committed(Some(_)) | Outcome::RolledBack(_) => drop(transition),
        }
        // A commitment that is or may be applied keeps what its result needs
        // of its entitlement for as long as the authority lives: the
        // standing then holds room for the resulting authority, which
        // reopening and reconciliation read.
        if matches!(outcome, Outcome::Committed(None) | Outcome::Uncertain(_)) {
            self.authority.entitle(op, resulting);
        }
        match outcome {
            Outcome::Committed(None) => Ok(match kind {
                MutationKind::PasswordChange => Completion::PasswordChanged,
                MutationKind::Enablement => Completion::Enabled,
                MutationKind::Disablement => Completion::Disabled,
                _ => Completion::Invalidated,
            }),
            Outcome::Committed(Some(refusal)) => Ok(Completion::Refused(refusal)),
            Outcome::RolledBack(error) => Err(ServiceError::Storage(error)),
            Outcome::Uncertain(_) => {
                let settlement = std::mem::replace(&mut op.settlement, Reservation::empty(Class::Ordinary));
                Ok(Completion::Uncertain(self.uncertain(op.id, kind, Expect::Authority { before, after }, None, None, settlement, true)))
            }
        }
    }

    /// Accepts a login under its throttle key for `address`: a limited key
    /// is refused without a failure; a non-string input fails without
    /// derivation; otherwise the password is verified against the current
    /// credential, even when the username does not match.
    pub(crate) fn begin_login(
        &mut self,
        username: CredentialText,
        password: CredentialText,
        address: &str,
    ) -> Result<Begun<'h>, ServiceError> {
        self.admit_normal()?;
        let sizes = self.sizes()?;
        let cover = self.cover(sizes, 0);
        let units = password.units().unwrap_or(&[]);
        let (child, writer_child) = self.child_bounds(|encoded| Request::Verify { password: units, encoded }.child_need().total());
        self.computation_fits(child)?;
        let held = units.len() as u64;
        let bytes = login_bytes(username.held_bytes(), password.held_bytes(), key_bytes(&username, address), held, cover.authority)?;
        let reserved = self.reserve_operation(bytes, cover, 0)?;
        let key = Key::new(&username, address);
        // Two authorities and the request's stored credential.
        self.accept(Work::Login { username, password, key }, 3, writer_child, reserved)
    }

    /// Accepts a password change by the initiating session: the current
    /// password is verified, then the new one validated and derived.
    pub(crate) fn begin_password_change(
        &mut self,
        initiating: &SessionRef,
        current: CredentialText,
        new: CredentialText,
        confirmation: CredentialText,
    ) -> Result<Begun<'h>, ServiceError> {
        self.admit_normal()?;
        let sizes = self.sizes()?;
        let growth = change_growth(sizes);
        let cover = self.cover(sizes, growth);
        self.transition_fits(cover, Credential::Writer)?;
        self.writer_fits_outstanding()?;
        let (current_units, new_units) = (current.units().unwrap_or(&[]), new.units().unwrap_or(&[]));
        let (child, writer_child) =
            self.child_bounds(|encoded| Request::Change { current: current_units, encoded, new: new_units }.child_need().total());
        self.computation_fits(child)?;
        let units = |t: &CredentialText| times(2, t.units().map_or(0, <[u16]>::len) as u64);
        let bytes = total(&[
            current.held_bytes(),
            new.held_bytes(),
            confirmation.held_bytes(),
            initiating.held_bytes(),
            times(3, cover.authority),
            times(2, cover.session),
            request_bound(&[units(&current), units(&new)], cover.authority),
            RESPONSE_MAX as u64,
        ])?;
        let reserved = self.reserve_operation(bytes, cover, growth)?;
        let session = initiating.clone();
        // The snapshot, the resulting authority, the authority read at
        // completion and the request's stored credential.
        self.accept(Work::Change { session, current, new, confirmation }, 4, writer_child, reserved)
    }

    /// Accepts enabling authentication with newly supplied credentials.
    pub(crate) fn begin_enable(
        &mut self,
        username: CredentialText,
        password: CredentialText,
        confirmation: CredentialText,
    ) -> Result<Begun<'h>, ServiceError> {
        self.admit_normal()?;
        let sizes = self.sizes()?;
        let growth = enable_growth(sizes);
        let cover = self.cover(sizes, growth);
        self.transition_fits(cover, Credential::Writer)?;
        self.writer_fits_outstanding()?;
        let units = password.units().unwrap_or(&[]);
        self.computation_fits(Request::Derive { password: units }.child_need().total())?;
        // The normalized username and its text are bounded as a throttle
        // key's are; validation reads the inputs in place.
        let inputs = total(&[username.held_bytes(), password.held_bytes(), confirmation.held_bytes()])?;
        let bytes = enable_bytes(inputs, key_bytes(&username, ""), times(2, units.len() as u64), cover.authority)?;
        let reserved = self.reserve_operation(bytes, cover, growth)?;
        let normalized = normalize_username(&username);
        let username = username_string(&normalized);
        let problems = new_password_problems(&password, &confirmation);
        drop(confirmation);
        if username.is_none() || !problems.is_empty() {
            let refusal = Refusal::InvalidNewCredentials { username_invalid: username.is_none(), password: problems };
            return Ok(Begun::Done(Completion::Refused(refusal)));
        }
        let username = username.expect("validated above");
        // The snapshot, the resulting authority and the authority read at
        // completion.
        self.accept(Work::Enable { username, password }, 3, 0, reserved)
    }

    /// Accepts disabling authentication by the initiating session,
    /// verifying the operator's username and current password.
    pub(crate) fn begin_disable(
        &mut self,
        initiating: &SessionRef,
        username: CredentialText,
        current: CredentialText,
    ) -> Result<Begun<'h>, ServiceError> {
        self.admit_normal()?;
        let sizes = self.sizes()?;
        // Disablement removes the session secret: it never grows the
        // authority, but what remains must still operate (C4-D02).
        let cover = self.cover(sizes, 0);
        self.transition_fits(cover, Credential::Disabled)?;
        let current_units = current.units().unwrap_or(&[]);
        let (child, writer_child) = self.child_bounds(|encoded| Request::Verify { password: current_units, encoded }.child_need().total());
        self.computation_fits(child)?;
        let units = times(2, current_units.len() as u64);
        let bytes = total(&[
            username.held_bytes(),
            current.held_bytes(),
            initiating.held_bytes(),
            times(3, cover.authority),
            times(2, cover.session),
            request_bound(&[units], cover.authority),
            RESPONSE_MAX as u64,
            key_bytes(&username, ""),
        ])?;
        let reserved = self.reserve_operation(bytes, cover, 0)?;
        let session = initiating.clone();
        // The snapshot, the resulting authority, the authority read at
        // completion and the request's stored credential.
        self.accept(Work::Disable { session, username, current }, 4, writer_child, reserved)
    }

    /// Global invalidation: advances the generation (checked) and removes
    /// every session atomically. A short operation and a security control:
    /// it keeps no headroom, is served while the installation can only be
    /// recovered (C4-D03), reserves its working bytes and its settlement
    /// before anything is read, both or neither, and its reservations pass
    /// with its result. It changes no stored size.
    pub(crate) fn invalidate_sessions(&mut self) -> Result<Completion, ServiceError> {
        self.admit()?;
        let sizes = self.sizes()?;
        let authority = sizes.authority_bytes();
        let settlement = self.reserve_ordinary(
            false,
            &[(Resource::AuthenticationSettlement, Need::new(1, settlement_bytes(authority, sizes.session_bytes())))],
            NOTHING,
        )?;
        let reservation = self.reserve_parent(total(&[times(4, authority), OPERATION_BYTES])?, false, Need::default())?;
        let (before, octets) = self.snapshot_within(authority)?;
        let after = before.0.clone();
        let mut op = Operation {
            id: 0,
            stage: Stage::Ready(Work::Enable { username: String::new(), password: CredentialText::Absent }),
            claim: None,
            covered: Cover { authority, session: sizes.session_bytes() },
            copies: 4,
            growth: 0,
            writer_child: 0,
            reservation,
            settlement,
            covering: Reservation::empty(Class::Ordinary),
            entitlement: Reservation::empty(Class::Ordinary),
            abandoned: false,
        };
        let completion = self.replace(&mut op, MutationKind::Invalidation, (before, octets), after, None);
        self.finish(op);
        completion
    }

    /// The valid session `token` names, if any (`getSession`). Sweeps
    /// expired sessions first when due; an expired session found is
    /// removed. Validity is judged at the transaction's own time.
    pub(crate) fn resolve_session(&mut self, token: &str) -> Result<Option<ResolvedSession>, ServiceError> {
        if !self.authority.state.borrow().admitting {
            return Err(ServiceError::AdmissionClosed);
        }
        if token.is_empty() {
            return Ok(None);
        }
        self.prepare_resolution()?;
        let (reservation, sizes) = self.reserve_short(token.len() as u64)?;
        let resolved = self.resolve_within(token, sizes);
        // The resolved session's text travels with this reservation.
        self.hold(reservation);
        resolved
    }

    /// What precedes a session's resolution: the due sweep and maintenance,
    /// within the standing maintenance reservation.
    fn prepare_resolution(&mut self) -> Result<(), ServiceError> {
        self.maintenance_failed = false;
        self.authority.sweep();
        self.maintain();
        self.ensure_ready()?;
        // Resolving a session authorizes a request: never for an authority
        // that cannot operate normally (C4-D03).
        self.operational.clone()
    }

    /// [`AuthenticationService::resolve_session`]'s transaction, within the
    /// working bytes its caller reserved for `sizes` (the authority's text
    /// and the largest session row, each twice).
    fn resolve_within(&mut self, token: &str, sizes: Sizes) -> Result<Option<ResolvedSession>, ServiceError> {
        let clock = Arc::clone(&self.authority.clock);
        let looked_up = self.transact(|tx| {
            let Some(authority) = store::read_authority_within(tx, sizes.authority_bytes())? else { return Ok(Lookup::Oversized) };
            let (true, Some(secret)) = (authority.enabled, &authority.session_secret) else { return Ok(Lookup::Invalid) };
            let id = secrets::session_id(token, secret);
            let Some(row) = read_session(tx, &id)? else { return Ok(Lookup::Invalid) };
            if expired(&row.expires_at, clock()) {
                tx.execute("DELETE FROM sessions WHERE id = ?1", [&row.id]).map_err(|e| store::sqlite(Object::Database, e))?;
                #[cfg(test)]
                fail_point()?;
                return Ok(Lookup::Invalid);
            }
            if row.generation != authority.generation || authority.operator_username.as_ref() != Some(&row.operator_username) {
                return Ok(Lookup::Invalid);
            }
            Ok(Lookup::Valid(row))
        });
        match looked_up {
            Outcome::Committed(Lookup::Valid(row)) => Ok(Some(ResolvedSession {
                operator_username: row.operator_username.clone(),
                csrf_secret: SecretText::new(row.csrf_secret.clone()),
                expires_at: row.expires_at.clone(),
                session: SessionRef { id: row.id.clone(), generation: row.generation },
            })),
            Outcome::Committed(Lookup::Invalid) => Ok(None),
            Outcome::Committed(Lookup::Oversized) => Err(ServiceError::Capacity { resource: Resource::Authentication, never: false }),
            // An uncertain lookup admits nothing. The only write it can
            // make, removing an expired row, changes no authority: either
            // state refuses that session, so there is nothing to reconcile;
            // the fenced store is re-established before further use.
            Outcome::RolledBack(error) | Outcome::Uncertain(error) => Err(ServiceError::Storage(error)),
        }
    }

    /// One request's own authority (NAA-WP5-C): the current mode, the
    /// session or visitor its evidence names, its CSRF evidence for a state
    /// change, the one action and target it is asked for and, for a keyed
    /// creation, the binding of its verified ticket, derived owner and
    /// derived fingerprint. Resolved under the gate's revision read before
    /// any durable authority, after every uncertain transition is
    /// reconciled; admitted only by
    /// [`Gate::admit`](super::admission::Gate::admit) at the actual
    /// acceptance. Nothing the request claims about its operator, owner or
    /// fingerprint is taken from it; the session's CSRF secret and the
    /// derivation keys never leave the authority.
    ///
    /// **Ownership (NAA-WP5-C-C1, F02).** The whole resolution is one
    /// admitted operation: the command's Authentication unit, topped up once
    /// to its whole working need before anything is read, covers the mode
    /// read, the keys (which own their bytes, split from it, for their whole
    /// lifetime), the session's resolution, the CSRF verification, the
    /// creation's ticket, workspace and binding, and the boxed result. No
    /// subordinate operation reserves a unit of its own. Whatever the outcome
    /// (an authorization, a denial or a failure), the unit and the bytes the
    /// retained answer holds stay with the answer until the request is
    /// released; only the working bytes are returned once it is resolved.
    pub(crate) fn authorize(&mut self, evidence: &Evidence) -> Result<Result<Authorization, Denied>, ServiceError> {
        self.admit()?;
        self.ensure_ready()?;
        self.operational.clone()?;
        let revision = self.authority.gate.current().ok_or(ServiceError::Unresolved)?;
        let workspace = match evidence.creation.as_deref() {
            None => 0,
            Some(creation) => match fingerprint_workspace(creation) {
                Some(workspace) => workspace,
                None => return Ok(Err(Denied::Fingerprint)),
            },
        };
        let sizes = self.sizes()?;
        let admitted = self.input.as_ref().map(|input| input.holds(Resource::Authentication).bytes);
        let working = total(&[
            times(2, sizes.authority_bytes()),
            times(2, sizes.session_bytes()),
            OPERATION_BYTES,
            security::SECURITY_BYTES,
            workspace,
            AUTHORIZE_WORKING_BYTES,
        ])?;
        let mut parent = self.reserve_parent(admitted.unwrap_or(0).saturating_add(working), false, Need::default())?;
        let resolved = self.authorize_within(evidence, revision, sizes, workspace, &mut parent);
        match admitted {
            // The answer keeps the unit and the admitted bytes (the
            // evidence, its holders and the boxed result) until released.
            Some(retained) => {
                let excess = parent.holds(Resource::Authentication).bytes.saturating_sub(retained);
                drop(parent.split(Resource::Authentication, Need::new(0, excess)));
                self.input = Some(parent);
            }
            // Called without an admitted command, nothing is retained.
            None => drop(parent),
        }
        resolved
    }

    /// [`AuthenticationService::authorize`] within its one `parent`
    /// reservation, which it never returns or replaces.
    fn authorize_within(
        &mut self,
        evidence: &Evidence,
        revision: u64,
        sizes: Sizes,
        workspace: u64,
        parent: &mut Reservation,
    ) -> Result<Result<Authorization, Denied>, ServiceError> {
        let action = evidence.binding.action();
        let write = action.purpose() == Purpose::Write;
        // A creation's binding is consumed only by the page that authorizes
        // its specification (F04).
        if evidence.creation.is_some() && action != Action::JobProceed {
            return Ok(Err(Denied::Creation));
        }
        // No session, visitor or mode is read for a capability, so it can
        // stand for none of them.
        if action.purpose() == Purpose::Capability {
            return Ok(CapabilityDigest::of(&evidence.session).ok_or(Denied::Capability).map(|digest| {
                let owner = Some(Owner::Capability(digest));
                Authorization::new(revision, Principal::Helper, None, false, evidence.binding, None, owner)
            }));
        }
        let issuing = action.owned_creation().is_some();
        let deleted_pages = action.concerns_deleted_pages();
        let enabled = self.read_enabled(sizes)?;
        let needs_keys = evidence.creation.is_some() || issuing || deleted_pages || (!enabled && write);
        let security = if needs_keys {
            let covering = parent
                .split(Resource::Authentication, Need::new(0, security::SECURITY_BYTES))
                .map_err(|_| ServiceError::Capacity { resource: Resource::Authentication, never: true })?;
            Some(self.derive_security(sizes, covering)?)
        } else {
            None
        };
        let (principal, expires_ms, session, visitor) = if enabled {
            if !self.authority.state.borrow().admitting {
                return Err(ServiceError::AdmissionClosed);
            }
            if evidence.session.is_empty() {
                return Ok(Err(Denied::Unauthenticated));
            }
            self.prepare_resolution()?;
            let Some(resolved) = self.resolve_within(&evidence.session, sizes)? else { return Ok(Err(Denied::Unauthenticated)) };
            let Some(expires_ms) = parse_iso_timestamp(resolved.expires_at()) else { return Ok(Err(Denied::Unauthenticated)) };
            if write && !security::verify_session_csrf(&resolved, &evidence.csrf) {
                return Ok(Err(Denied::Csrf));
            }
            (Principal::Operator, Some(expires_ms), Some(resolved), None)
        } else {
            // Disabled mode: every visitor is admitted; a state change only
            // with its own cookie-bound visitor CSRF.
            let visitor = security::Visitor::new(&evidence.visitor);
            if write {
                let (Some(keys), Some(visitor)) = (&security, visitor) else { return Ok(Err(Denied::Csrf)) };
                if !keys.verify_visitor_csrf(visitor, &evidence.csrf) {
                    return Ok(Err(Denied::Csrf));
                }
            }
            (Principal::Visitor, None, None, visitor)
        };
        let creation = match (&evidence.creation, &security) {
            (None, _) => None,
            (Some(creation), Some(keys)) => match bind_creation(keys, creation, session.as_ref(), visitor, workspace) {
                Ok(binding) => Some(binding),
                Err(denied) => return Ok(Err(denied)),
            },
            (Some(_), None) => unreachable!("a creation derives its keys"),
        };
        // An owner is derived here, from the principal this request's own
        // evidence established, never taken from the request (NAA-TKT-D02,
        // D03).
        let owner = match (issuing, &security) {
            (false, Some(keys)) if deleted_pages => {
                let owner = match (&session, visitor) {
                    (Some(session), _) => keys.page_undo_owner(security::PageUndoOwner::Session(session)),
                    (None, Some(visitor)) => keys.page_undo_owner(security::PageUndoOwner::Visitor(visitor)),
                    (None, None) => None,
                };
                owner.map(Owner::DeletedPages)
            }
            (false, _) => None,
            (true, Some(keys)) => {
                let owner = match (&session, visitor) {
                    (Some(session), _) => keys.creation_owner_key(security::CreationOwner::Operator(session)),
                    (None, Some(visitor)) => keys.creation_owner_key(security::CreationOwner::Visitor(visitor)),
                    (None, None) => None,
                };
                match owner {
                    Some(owner) => Some(Owner::Creation(owner.issuance())),
                    None => return Ok(Err(Denied::Owner)),
                }
            }
            (true, None) => unreachable!("an issuance derives its keys"),
        };
        Ok(Ok(Authorization::new(revision, principal, expires_ms, write, evidence.binding, creation, owner)))
    }

    /// The installation's fixed-purpose security derivations (NAA-WP5-A,
    /// [`super::security`]), keyed from the authority's persistent pepper in
    /// one short read, within a short reservation that also counts the
    /// derived keys. The keys own that reservation ([`Security`]) for their
    /// whole lifetime, whether retained or not: it is never returned, merged
    /// into a result or held apart from them, and it ends only when they are
    /// dropped (WP5-A receiver, NAA-WP5-C). Deriving authorizes nothing, so
    /// it is served while the installation can only be recovered (C4-D03):
    /// settling previously accepted work may need it. The pepper's copy is
    /// cleared once the keys are derived.
    pub(crate) fn security(&mut self) -> Result<Security<'h>, ServiceError> {
        self.admit()?;
        let (reservation, sizes) = self.reserve_short(security::SECURITY_BYTES)?;
        self.derive_security(sizes, reservation)
    }

    /// The keys, owning `covering` (at least [`security::SECURITY_BYTES`]),
    /// read within working bytes their caller already holds for `sizes`.
    fn derive_security(&mut self, sizes: Sizes, covering: Reservation) -> Result<Security<'h>, ServiceError> {
        let derived = self.read(move |tx| {
            let Some(authority) = store::read_authority_within(tx, sizes.authority_bytes())? else { return Ok(None) };
            let snapshot = Snapshot(authority);
            // A refused form returns its reservation here, with no keys.
            Ok(Some(Security::derive(&snapshot.0.csrf_pepper, covering).ok()))
        });
        match derived? {
            Some(Some(security)) => Ok(security),
            // The schema admits only the stored form.
            Some(None) => Err(ServiceError::Storage(AuthError::Inconsistent)),
            None => Err(ServiceError::Capacity { resource: Resource::Authentication, never: false }),
        }
    }

    /// The authority's enablement standing, read in one short read within a
    /// short reservation returned with the answer. Reading it authorizes
    /// nothing, so it is served while the installation can only be
    /// recovered (C4-D03), and reports that. The authority's copy is cleared
    /// once read.
    pub(crate) fn enablement(&mut self) -> Result<Enablement, ServiceError> {
        self.admit()?;
        let (reservation, sizes) = self.reserve_short(0)?;
        let enabled = self.read_enabled(sizes);
        drop(reservation);
        Ok(Enablement { enabled: enabled?, operational: self.operational.is_ok() })
    }

    /// The stored enablement, read within working bytes the caller already
    /// holds for `sizes`.
    fn read_enabled(&mut self, sizes: Sizes) -> Result<bool, ServiceError> {
        let enabled = self.read(|tx| {
            let Some(authority) = store::read_authority_within(tx, sizes.authority_bytes())? else { return Ok(None) };
            Ok(Some(Snapshot(authority).0.enabled))
        });
        match enabled? {
            Some(enabled) => Ok(enabled),
            None => Err(ServiceError::Capacity { resource: Resource::Authentication, never: false }),
        }
    }

    /// Individual logout (`logout`): revokes the session `token` names,
    /// leaving every other session and the generation as they are. A
    /// security control, served while the installation can only be
    /// recovered (C4-D03). Its working bytes and settlement (the removed row
    /// and what its reconciliation reads) are reserved before anything is
    /// read, both or neither, so it never needs fresh admission once it has
    /// found its row.
    pub(crate) fn logout(&mut self, token: &str) -> Result<Completion, ServiceError> {
        self.admit()?;
        if token.is_empty() {
            return Ok(Completion::LoggedOut(false));
        }
        let sizes = self.sizes()?;
        let settlement = self.reserve_ordinary(
            false,
            &[(Resource::AuthenticationSettlement, Need::new(1, times(2, sizes.session_bytes().max(SESSION_ROW_BYTES))))],
            NOTHING,
        )?;
        let (reservation, sizes) = self.reserve_short(token.len() as u64)?;
        let completion = self.revoke(token, sizes, settlement);
        self.hold(reservation);
        completion
    }

    /// [`AuthenticationService::logout`] within the reservations made for
    /// `sizes`.
    fn revoke(&mut self, token: &str, sizes: Sizes, settlement: Reservation) -> Result<Completion, ServiceError> {
        let found = self.read(|tx| {
            let Some(authority) = store::read_authority_within(tx, sizes.authority_bytes())? else { return Ok(Err(())) };
            match &authority.session_secret {
                Some(secret) => read_session(tx, &secrets::session_id(token, secret)).map(Ok),
                None => Ok(Ok(None)),
            }
        })?;
        let Ok(found) = found else { return Err(ServiceError::Capacity { resource: Resource::Authentication, never: false }) };
        let Some(prior) = found else { return Ok(Completion::LoggedOut(false)) };
        let target = &prior;
        let gate = Arc::clone(&self.authority.gate);
        let transition = gate.transition();
        let outcome = self.transact(|tx| {
            if read_session(tx, &target.id)?.as_ref() != Some(target) {
                return Ok(false);
            }
            tx.execute("DELETE FROM sessions WHERE id = ?1", [&target.id]).map_err(|e| store::sqlite(Object::Database, e))?;
            #[cfg(test)]
            fail_point()?;
            Ok(true)
        });
        match &outcome {
            Outcome::Committed(true) => transition.applied(),
            Outcome::Uncertain(_) => transition.uncertain(),
            Outcome::Committed(false) | Outcome::RolledBack(_) => drop(transition),
        }
        match outcome {
            Outcome::Committed(revoked) => {
                self.hold(settlement);
                Ok(Completion::LoggedOut(revoked))
            }
            Outcome::RolledBack(error) => Err(ServiceError::Storage(error)),
            Outcome::Uncertain(_) => {
                Ok(Completion::Uncertain(self.uncertain(0, MutationKind::Logout, Expect::Removed { prior }, None, None, settlement, true)))
            }
        }
    }

    /// Ends this service: reconciles what it can and closes the connection
    /// checked. Obligations stay with the authority, whose settlement
    /// confirms closure through the owner's standing.
    pub(crate) fn close(mut self) -> Result<(), ServiceError> {
        let reconciled = if self.authority.state.borrow().pending.is_empty() { Ok(()) } else { self.reconcile_all() };
        let closed = match self.store.take() {
            Some(store) => store.close().map_err(ServiceError::Storage),
            None => Ok(()),
        };
        reconciled.and(closed)
    }

    /// The sizes reservations are computed from: the authority's text, the
    /// largest session row and an operation record.
    #[cfg(test)]
    pub(crate) fn sizing(&mut self) -> (u64, u64, u64) {
        let sizes = self.sizes().expect("an open store");
        (sizes.authority_bytes(), sizes.session_bytes(), OPERATION_BYTES)
    }

    #[cfg(test)]
    pub(crate) fn raw(&self) -> &rusqlite::Connection {
        self.store.as_ref().expect("an open store").raw()
    }

}

impl Drop for AuthenticationService<'_> {
    fn drop(&mut self) {
        // The store's own drop closes its connection checked; a failure
        // passes into the owner's custody.
        self.store = None;
        self.authority.serving.set(false);
    }
}

impl fmt::Debug for AuthenticationService<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticationService").field("reopen", &self.reopen).finish_non_exhaustive()
    }
}

enum Issue {
    Inserted,
    Superseded,
    Clock,
}

enum Lookup {
    Valid(SessionRow),
    Invalid,
    /// The authority holds more than was reserved for reading it.
    Oversized,
}

/// Whether `session` is valid under `authority` at `now`: its row exists,
/// unexpired, of the enabled authority's operator and generation.
fn session_valid(tx: &Transaction<'_>, authority: &Authority, session: &SessionRef, now: i64) -> Result<bool, AuthError> {
    let Some(row) = read_session(tx, &session.id)? else { return Ok(false) };
    Ok(authority.enabled
        && row.generation == authority.generation
        && session.generation == authority.generation
        && authority.operator_username.as_ref() == Some(&row.operator_username)
        && !expired(&row.expires_at, now))
}

/// The bytes `authority`'s text holds: what reading an equal stored
/// authority materializes.
fn materialized(authority: &Authority) -> u64 {
    let optional = |text: &Option<String>| text.as_ref().map_or(0, String::len);
    let activation = if authority.retired { "retired" } else { "eligible" };
    (2 * 32 + activation.len()
        + optional(&authority.operator_username)
        + optional(&authority.password_hash)
        + optional(&authority.session_secret)
        + authority.csrf_pepper.len()) as u64
}

/// Reads an uncertain mutation's postcondition. The current authority is
/// read only where the facts need it, and only if it is no larger than the
/// state the facts name (whose settlement reservation counts one more such
/// copy): a larger one is neither, so unresolved, unread.
fn observe(tx: &Transaction<'_>, expect: &Expect) -> Result<Disposition, AuthError> {
    let current = |limit: u64| store::read_authority_within(tx, limit);
    let count = |sql: &str, value: Option<&str>| -> Result<i64, AuthError> {
        match value {
            Some(value) => tx.query_row(sql, [value], |row| row.get(0)),
            None => tx.query_row(sql, [], |row| row.get(0)),
        }
        .map_err(|e| store::sqlite(Object::Database, e))
    };
    Ok(match expect {
        Expect::Issued { id, operator, csrf, generation, before } => {
            let Some(current) = current(materialized(&before.0))? else { return Ok(Disposition::Unresolved) };
            match read_session(tx, id)? {
                Some(found)
                    if found.operator_username == *operator
                        && found.csrf_secret.as_str() == csrf.as_str()
                        && found.generation == *generation
                        && current == before.0 =>
                {
                    Disposition::Applied
                }
                None if current == before.0 => Disposition::NotApplied,
                _ => Disposition::Unresolved,
            }
        }
        Expect::Removed { prior } => match read_session(tx, &prior.id)? {
            None => Disposition::Applied,
            Some(found) if found == *prior => Disposition::NotApplied,
            Some(_) => Disposition::Unresolved,
        },
        Expect::Authority { before, after } => {
            let limit = materialized(&before.0).max(materialized(&after.0));
            let Some(current) = current(limit)? else { return Ok(Disposition::Unresolved) };
            let sessions = count("SELECT count(*) FROM sessions", None)?;
            if current == after.0 && sessions == 0 {
                Disposition::Applied
            } else if current == before.0 {
                Disposition::NotApplied
            } else {
                Disposition::Unresolved
            }
        }
        Expect::Cleaned { cutoff } => {
            if count("SELECT count(*) FROM sessions WHERE expires_at <= ?1", Some(cutoff))? == 0 {
                Disposition::Applied
            } else {
                Disposition::NotApplied
            }
        }
    })
}

/// The production computation program: this executable in its private
/// computation mode.
pub(crate) fn worker_program() -> std::io::Result<Program> {
    let path = std::env::current_exe()?;
    Program::new(&path, &[path.as_os_str(), std::ffi::OsStr::new(computation::COMPUTE_FLAG)])
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

