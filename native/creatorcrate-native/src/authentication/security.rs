//! Fixed-purpose native security and application-ownership derivations
//! (NAA-WP5-A; NAA-WP5-D02, NAA-D09, NAA-D10): dormant.
//!
//! Every operation reproduces one outgoing purpose byte for byte:
//!
//! - **Pre-login and per-session CSRF** (`deriveCsrfToken`,
//!   `verifyCsrfToken`): HMAC-SHA256 of `csrf`, keyed by the text of the
//!   `cc_csrf` cookie secret or of the session row's CSRF secret.
//! - **Disabled-mode visitor CSRF** (`deriveDisabledModeCsrfToken`):
//!   HMAC-SHA256 of the visitor secret, keyed by the pepper's text.
//! - **Page deletion Undo** owner key and token (`noteDeletionHmac`):
//!   HMAC-SHA256 keyed by the pepper's text over the byte 0xff followed by
//!   `JSON.stringify` of a fixed tuple. The 0xff byte never occurs in UTF-8,
//!   which keeps these messages outside what the disabled-mode derivation,
//!   whose input a visitor chooses and whose output it reads, can sign.
//! - **Creation operations** (`creation-operation-service.js`): HMAC-SHA256
//!   over length-prefixed fields (each a 32-bit big-endian byte length and
//!   the bytes), keyed by HKDF-SHA256 of the hex-decoded pepper bytes with
//!   salt `creatorcrate.creation-operations` and one `info` per purpose: the
//!   owner key, original (`cco1`) and recovery (`ccr1`) tickets with their
//!   distinct labels, the version-1 payload fingerprint, and the 16-byte
//!   public installation identifier carried by every ticket.
//!
//! **Confinement.** The keys are derived inside the authentication module
//! from the authority's stored pepper ([`super::service::AuthenticationService::security`])
//! and never leave [`Security`]: there is no generic MAC, no caller-chosen
//! key, label or HKDF domain, and no accessor for the pepper or a derived
//! key. Identities that carry authority are typed: a per-session derivation
//! takes the [`ResolvedSession`] the service resolved, operator ownership its
//! operator, and disabled-mode derivations a [`Visitor`]. Owner keys exist
//! only as derivation results ([`PageUndoOwnerKey`], [`CreationOwnerKey`]);
//! stored owner keys are only compared with them, and a Page Undo token or
//! a ticket is derived only for its own owner. Derived tokens, tickets,
//! owner keys and fingerprints are values the outgoing implementation
//! already shows the browser or stores; nothing else leaves. Nothing here
//! decides the authentication mode, admits an operation or orders anything
//! against a security transition: that is request-bound authorization
//! (NAA-WP5-C).
//!
//! **Identities kept apart.** The application database's creation
//! generation is ticket text and is never the authentication generation;
//! the [`CryptographicInstallationId`] is derived from the pepper and is
//! neither the native installation identity nor the store identity of the
//! lifecycle evidence.
//!
//! **Recovery compatibility.** A derivation depends only on the pepper's
//! stored text and its purpose's own inputs, never on the store's
//! incarnation, the authentication generation, the enablement mode or any
//! recovery material, so restart, password and mode changes, conversion and
//! a recovered original pepper reproduce every value.
//!
//! **Resources.** [`Security`] is fixed-size ([`SECURITY_BYTES`]) and is
//! reserved with the short read that derives it. Every derivation streams
//! its message into the MAC: nothing proportional to an input is copied
//! except the sort order of a fingerprint set ([`Intent::held_bytes`]), and
//! the outputs are fixed-size or bounded by the ticket format
//! ([`TICKET_TEXT_BYTES`]).

mod canonical;
#[cfg(test)]
pub(super) mod tests;

use std::fmt;
use std::marker::PhantomData;

use base64::Engine as _;
use hmac::{KeyInit as _, Mac as _};
use zeroize::Zeroizing;

use super::secrets::{self, RandomError, SecretText, pepper};
use super::service::{AuthenticationAuthority, ResolvedSession};
use crate::jobs::resources::Reservation;
pub(crate) use canonical::js_number;
use canonical::{Decoded, MAX_SAFE_INTEGER, decimal, json_string, lower_hex};

const CSRF_PURPOSE: &[u8] = b"csrf";
const UNDO_DOMAIN: &[u8] = &[0xFF];
const HKDF_SALT: &[u8] = b"creatorcrate.creation-operations";
const INFO_TICKET: &[u8] = b"creatorcrate/creation-operation/ticket-mac/v1";
const INFO_OWNER: &[u8] = b"creatorcrate/creation-operation/owner-key/v1";
const INFO_FINGERPRINT: &[u8] = b"creatorcrate/creation-operation/payload-fingerprint/v1";
const INFO_INSTALLATION: &[u8] = b"creatorcrate/creation-operation/installation-id/v1";
const TICKET_MAC_LABEL: &[u8] = b"creatorcrate.creation-ticket.v1";
const RECOVERY_TICKET_MAC_LABEL: &[u8] = b"creatorcrate.creation-recovery-ticket.v1";
const OWNER_LABEL: &[u8] = b"creatorcrate.creation-owner.v1";
const FINGERPRINT_LABEL: &[u8] = b"creatorcrate.creation-fingerprint.v1";
const TICKET_PREFIX: &str = "cco1";
const RECOVERY_TICKET_PREFIX: &str = "ccr1";
/// `MAX_CREATION_TICKET_LENGTH`, in UTF-16 code units.
const MAX_TICKET_UNITS: usize = 768;
/// `MAX_OWNER_IDENTITY_LENGTH`, in UTF-16 code units.
const MAX_OWNER_IDENTITY_UNITS: usize = 512;
/// `CURRENT_FINGERPRINT_VERSION`, the only version ever issued.
pub(crate) const FINGERPRINT_VERSION: i64 = 1;

/// The bytes a [`Security`] holds.
pub(crate) const SECURITY_BYTES: u64 = std::mem::size_of::<Security<'static>>() as u64;
/// The longest ticket text [`Security::creation_ticket`] can produce: a
/// 395-byte payload (the longest valid type and scope, the largest safe
/// deadline), 527 Base64url characters, its MAC and prefix.
pub(crate) const TICKET_TEXT_BYTES: usize = 576;

/// HMAC-SHA256 fed incrementally, so no message is materialized.
struct Mac(hmac::Hmac<sha2::Sha256>);

impl Mac {
    fn keyed(key: &[u8]) -> Mac {
        Mac(hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes a key of any length"))
    }

    fn raw(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// One length-prefixed field (`lengthPrefixed`); every caller has
    /// checked that its length fits 32 bits.
    fn field(&mut self, bytes: &[u8]) {
        self.0.update(&field_length(bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
    }

    fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(&self.0.finalize().into_bytes());
        out
    }
}

fn field_length(length: u64) -> u32 {
    u32::try_from(length).expect("a length-prefixed field fits 32 bits")
}

fn hex(bytes: &[u8]) -> String {
    String::from(secrets::lower_hex(bytes).as_str())
}

fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && ctutils::CtEq::ct_eq(a, b).to_bool()
}

/// The outgoing comparison of a submitted CSRF token with the expected
/// 64-character one: equal UTF-16 lengths, then a constant-time comparison
/// of the UTF-8 bytes. Where the UTF-16 lengths agree but the byte lengths
/// do not (a non-ASCII submission), `timingSafeEqual` throws and the
/// outgoing request fails with an error; it is refused here.
fn submitted_matches(submitted: &str, expected: &str) -> bool {
    let units = if submitted.len() > 3 * expected.len() { usize::MAX } else { submitted.encode_utf16().count() };
    units == expected.len() && equal(submitted.as_bytes(), expected.as_bytes())
}

/// The UTF-16 length of `text`, counted only as far as `limit` allows.
fn units_within(text: &str, limit: usize) -> Option<usize> {
    if text.len() > 3 * limit {
        return None;
    }
    Some(text.encode_utf16().count()).filter(|units| *units <= limit)
}

/// A browser-visible CSRF token: the 64 lowercase hexadecimal digits of its
/// HMAC-SHA256.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CsrfToken(String);

impl CsrfToken {
    fn of(digest: &[u8; 32]) -> CsrfToken {
        CsrfToken(hex(digest))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

// A token is a bearer value for its session's forms: the copy this process
// derived is cleared once it is no longer needed.
impl Drop for CsrfToken {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl fmt::Debug for CsrfToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CsrfToken(..)")
    }
}

fn csrf_token(secret: &str) -> CsrfToken {
    let mut mac = Mac::keyed(secret.as_bytes());
    mac.raw(CSRF_PURPOSE);
    CsrfToken::of(&mac.finish())
}

/// `generateAnonCsrf`: a fresh pre-login `cc_csrf` cookie secret and its
/// form token.
pub(crate) fn pre_login_csrf() -> Result<(SecretText, CsrfToken), RandomError> {
    let secret = secrets::csrf_secret()?;
    let token = csrf_token(secret.expose());
    Ok((secret, token))
}

/// The pre-login form token of a `cc_csrf` cookie secret; `None` without
/// one (the outgoing form then carries an empty token).
pub(crate) fn pre_login_csrf_token(cookie_secret: &str) -> Option<CsrfToken> {
    (!cookie_secret.is_empty()).then(|| csrf_token(cookie_secret))
}

/// `verifyAnonCsrf`: whether `submitted` is the token of the `cc_csrf`
/// cookie secret. An empty submission or secret is never valid.
pub(crate) fn verify_pre_login_csrf(submitted: &str, cookie_secret: &str) -> bool {
    !submitted.is_empty() && !cookie_secret.is_empty() && submitted_matches(submitted, csrf_token(cookie_secret).as_str())
}

/// The per-session CSRF token of a resolved session; `None` for a session
/// without a CSRF secret, which the outgoing middleware treats as anonymous.
pub(crate) fn session_csrf_token(session: &ResolvedSession) -> Option<CsrfToken> {
    let secret = session.csrf_secret.expose();
    (!secret.is_empty()).then(|| csrf_token(secret))
}

/// `verifyCsrfToken` against a resolved session's own CSRF secret.
pub(crate) fn verify_session_csrf(session: &ResolvedSession, submitted: &str) -> bool {
    let secret = session.csrf_secret.expose();
    !submitted.is_empty() && !secret.is_empty() && submitted_matches(submitted, csrf_token(secret).as_str())
}

/// The disabled-mode browser identity: the `cc_csrf_anon` visitor secret as
/// the web layer decoded it from the cookie (or the secret minted for this
/// very response). It is the input of the visitor's derivations and is
/// never itself an owner key.
#[derive(Clone, Copy)]
pub(crate) struct Visitor<'a>(&'a str);

impl<'a> Visitor<'a> {
    /// `None` for an absent or empty cookie, which identifies nobody.
    pub(crate) fn new(secret: &'a str) -> Option<Visitor<'a>> {
        (!secret.is_empty()).then_some(Visitor(secret))
    }

    /// A new visitor secret for a browser without one (`generateCsrfSecret`).
    pub(crate) fn mint() -> Result<SecretText, RandomError> {
        secrets::csrf_secret()
    }
}

impl fmt::Debug for Visitor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Visitor(..)")
    }
}

/// The public, non-secret creation-operation installation identifier
/// (`installationId`): 16 HKDF bytes, written as 32 lowercase hexadecimal
/// digits. Pepper-derived; distinct from the native installation identity
/// and from the authentication store identity.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CryptographicInstallationId([u8; 16]);

impl CryptographicInstallationId {
    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }
}

impl fmt::Debug for CryptographicInstallationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CryptographicInstallationId({})", self.hex())
    }
}

/// The owner of a Page deletion: the session when authentication is
/// enabled, the visitor when it is disabled; neither falls back to the
/// other (`resolvePageDeletionOwnerKey`).
#[derive(Clone, Copy)]
pub(crate) enum PageUndoOwner<'a> {
    Session(&'a ResolvedSession),
    Visitor(Visitor<'a>),
}

/// A Page deletion owner key (`deriveNoteDeletionOwnerKey`), only ever
/// derived. A request that names one is served only as the one derived from
/// its own evidence ([`PageUndoOwnerKey::is`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageUndoOwnerKey([u8; 32]);

impl PageUndoOwnerKey {
    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }

    /// Whether a stored receipt's owner key is this one, in constant time
    /// (`hexValuesMatch`).
    pub(crate) fn is(&self, stored: &str) -> bool {
        equal(stored.as_bytes(), self.hex().as_bytes())
    }
}

impl fmt::Debug for PageUndoOwnerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PageUndoOwnerKey(..)")
    }
}

/// The immutable identity of a Page deletion receipt the Undo token binds
/// (`note_deletion_snapshots`): its id and owner key (64 lowercase
/// hexadecimal digits each), the Page id and the expiry, both integers
/// JavaScript represents exactly.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageUndoReceipt<'a> {
    deletion_id: &'a str,
    owner_key: &'a str,
    note_id: i64,
    expires_at: i64,
}

impl<'a> PageUndoReceipt<'a> {
    pub(crate) fn new(deletion_id: &'a str, owner_key: &'a str, note_id: i64, expires_at: i64) -> Option<PageUndoReceipt<'a>> {
        let valid = lower_hex(deletion_id, 64)
            && lower_hex(owner_key, 64)
            && (1..=MAX_SAFE_INTEGER).contains(&note_id)
            && (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&expires_at);
        valid.then_some(PageUndoReceipt { deletion_id, owner_key, note_id, expires_at })
    }
}

/// A Page deletion Undo token: derived on demand, never stored.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PageUndoToken([u8; 32]);

impl PageUndoToken {
    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }
}

impl fmt::Debug for PageUndoToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PageUndoToken(..)")
    }
}

/// Why an Undo token was refused; the outgoing service reports both as
/// `UNDO_UNAVAILABLE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoRefusal {
    /// The receipt is not this owner's.
    NotOwned,
    /// The submitted token is not the receipt's.
    TokenInvalid,
}

/// The owner of a creation operation (`creationOwnerSubject`): the
/// session's operator when authentication is enabled, so signing in again
/// recovers the same operations; the visitor when it is disabled. Neither
/// falls back to the other.
#[derive(Clone, Copy)]
pub(crate) enum CreationOwner<'a> {
    Operator(&'a ResolvedSession),
    Visitor(Visitor<'a>),
}

/// A pseudonymous creation-operation owner key (`deriveOwnerKey`), only ever
/// derived. Tickets bind its hexadecimal text.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CreationOwnerKey(String);

impl CreationOwnerKey {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether a stored operation's owner key is this one, in constant time.
    pub(crate) fn is(&self, stored: &str) -> bool {
        equal(stored.as_bytes(), self.0.as_bytes())
    }
}

impl fmt::Debug for CreationOwnerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CreationOwnerKey(..)")
    }
}

impl CreationOwnerKey {
    /// The fixed-size owner an issuance authorization carries.
    pub(in crate::authentication) fn issuance(&self) -> IssuanceOwner {
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(self.0.as_bytes().chunks_exact(2)) {
            let digit = |d: u8| (d as char).to_digit(16).unwrap_or(0) as u8;
            *byte = digit(pair[0]) << 4 | digit(pair[1]);
        }
        IssuanceOwner(bytes)
    }
}

/// The creation owner key the authority derived for one issuance
/// authorization (NAA-TKT-D02, D03), held fixed-size from the authorization
/// through its accepted issuance to the signing of its committed row. Only
/// the authority makes one, from a derivation; nothing takes it from a
/// request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct IssuanceOwner([u8; 32]);

impl IssuanceOwner {
    /// The owner key's text, as the ledger stores it.
    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }

    /// The owner key the ticket MAC binds.
    pub(in crate::authentication) fn key(&self) -> CreationOwnerKey {
        CreationOwnerKey(hex(&self.0))
    }
}

impl fmt::Debug for IssuanceOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IssuanceOwner(..)")
    }
}

/// A fixed Page deletion owner for tests outside the authority.
#[cfg(test)]
pub(crate) fn tests_page_undo_owner() -> PageUndoOwnerKey {
    PageUndoOwnerKey([0x22; 32])
}

/// A fixed issuance owner for tests outside the authority.
#[cfg(test)]
pub(crate) fn tests_issuance_owner() -> IssuanceOwner {
    IssuanceOwner([0x11; 32])
}

/// A new creation operation id (`randomBytes(16).toString('hex')`).
pub(crate) fn creation_operation_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    super::secrets::fill_random(&mut bytes).ok()?;
    Some(hex(&bytes))
}

/// Which ticket: the original, deliver-capable one or the verification-only
/// recovery ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capability {
    Deliver,
    Verify,
}

impl Capability {
    fn label(self) -> &'static [u8] {
        match self {
            Capability::Deliver => TICKET_MAC_LABEL,
            Capability::Verify => RECOVERY_TICKET_MAC_LABEL,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Capability::Deliver => TICKET_PREFIX,
            Capability::Verify => RECOVERY_TICKET_PREFIX,
        }
    }
}

/// The immutable row identity a ticket is a MAC over (`requireRowIdentity`):
/// the application database's creation generation and the operation id (32
/// lowercase hexadecimal digits each), its type and target scope, and its
/// admission deadline, a positive safe integer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TicketIdentity<'a> {
    generation: &'a str,
    operation_id: &'a str,
    operation_type: &'a str,
    target_scope: &'a str,
    admission_deadline: i64,
}

impl<'a> TicketIdentity<'a> {
    pub(crate) fn new(
        generation: &'a str,
        operation_id: &'a str,
        operation_type: &'a str,
        target_scope: &'a str,
        admission_deadline: i64,
    ) -> Option<TicketIdentity<'a>> {
        let valid = lower_hex(generation, 32)
            && lower_hex(operation_id, 32)
            && canonical::operation_type(operation_type)
            && canonical::target_scope(target_scope)
            && (1..=MAX_SAFE_INTEGER).contains(&admission_deadline);
        valid.then_some(TicketIdentity { generation, operation_id, operation_type, target_scope, admission_deadline })
    }
}

/// A creation ticket's text.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CreationTicket(String);

impl CreationTicket {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The ticket's text, moved, not copied, into storage that is cleared
    /// once dropped.
    pub(crate) fn into_text(mut self) -> Zeroizing<String> {
        Zeroizing::new(std::mem::take(&mut self.0))
    }
}

// A ticket is a bearer credential for its owner's creation: the copy this
// process signed is cleared once it is no longer needed.
impl Drop for CreationTicket {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl fmt::Debug for CreationTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CreationTicket(..)")
    }
}

/// Why a ticket was refused, in the order `verifyTicket` checks; each
/// carries its outgoing code and nothing of the ticket or its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TicketRefusal {
    Malformed,
    UnsupportedVersion,
    ForeignInstallation,
    /// Forged, altered, or another owner's: indistinguishable by design.
    Invalid,
    TypeMismatch,
    ScopeMismatch,
    VerifyOnly,
    GenerationFenced,
    AdmissionExpired,
}

impl TicketRefusal {
    pub(crate) fn code(self) -> &'static str {
        match self {
            TicketRefusal::Malformed => "TICKET_MALFORMED",
            TicketRefusal::UnsupportedVersion => "TICKET_UNSUPPORTED_VERSION",
            TicketRefusal::ForeignInstallation => "TICKET_FOREIGN_INSTALLATION",
            TicketRefusal::Invalid => "TICKET_INVALID",
            TicketRefusal::TypeMismatch => "TICKET_TYPE_MISMATCH",
            TicketRefusal::ScopeMismatch => "TICKET_SCOPE_MISMATCH",
            TicketRefusal::VerifyOnly => "TICKET_VERIFY_ONLY",
            TicketRefusal::GenerationFenced => "TICKET_GENERATION_FENCED",
            TicketRefusal::AdmissionExpired => "TICKET_ADMISSION_EXPIRED",
        }
    }
}

/// The claims of a ticket verified for its owner, type and scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedTicket {
    capability: Capability,
    generation: String,
    operation_id: String,
    operation_type: String,
    target_scope: String,
    admission_deadline: i64,
}

impl VerifiedTicket {
    pub(crate) fn capability(&self) -> Capability {
        self.capability
    }

    /// The application database's creation generation the ticket was issued
    /// in (never the authentication generation).
    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub(crate) fn operation_type(&self) -> &str {
        &self.operation_type
    }

    pub(crate) fn target_scope(&self) -> &str {
        &self.target_scope
    }

    pub(crate) fn admission_deadline(&self) -> i64 {
        self.admission_deadline
    }

    /// The ticket's own refusals for a first admission (`verifyTicket` with
    /// `purpose: 'admit'`): a recovery ticket never binds a payload, and an
    /// original one only in the current creation generation and before its
    /// deadline. This classifies the ticket; it admits nothing (WP5-C).
    pub(crate) fn admission(&self, current_generation: &str, now_ms: i64) -> Result<(), TicketRefusal> {
        if self.capability != Capability::Deliver {
            return Err(TicketRefusal::VerifyOnly);
        }
        if self.generation != current_generation {
            return Err(TicketRefusal::GenerationFenced);
        }
        if now_ms >= self.admission_deadline {
            return Err(TicketRefusal::AdmissionExpired);
        }
        Ok(())
    }
}

/// One value of a domain's canonical intent (`encodeFingerprintFields`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum IntentValue<'a> {
    /// `null`.
    Absent,
    /// Exact UTF-8 text.
    Text(&'a str),
    /// A safe integer.
    Integer(i64),
    Boolean(bool),
    /// An ordered association.
    List(&'a [&'a str]),
    /// An unordered set, encoded sorted bytewise; duplicates are refused.
    Set(&'a [&'a str]),
    /// A dynamic default resolved later (`/^[a-z][a-z0-9_.-]{0,63}$/`).
    Sentinel(&'a str),
    /// The digest of an uploaded file part (64 lowercase hex digits).
    Sha256(&'a str),
}

/// Why an intent was refused; the outgoing encoder throws for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntentRefusal {
    /// Invalid (`/^[a-z][a-zA-Z0-9_.]{0,63}$/`) or repeated field name.
    FieldName,
    /// An integer outside the safe range, or a malformed sentinel or digest.
    Value,
    SetDuplicate,
    /// A field longer than its 32-bit length prefix.
    TooLong,
    /// The sets' sort order needs more than the workspace reserved for it.
    Workspace,
}

/// A validated canonical intent, encoded on demand by streaming. Its sets'
/// sort order is the only working state it holds.
#[derive(Debug)]
pub(crate) struct Intent<'a> {
    fields: &'a [(&'a str, IntentValue<'a>)],
    /// Every set's members, sorted, one set after another in field order.
    sorted: Vec<&'a str>,
    length: u64,
}

impl<'a> Intent<'a> {
    /// The bytes the sets' sort order of `fields` will hold, computed
    /// (checked) from the fields alone, before anything is allocated; `None`
    /// if they cannot even be counted. A caller reserves at least this
    /// before [`Intent::within`] (WP5-A receiver, NAA-WP5-C): streaming the
    /// MAC input bounds nothing else.
    pub(crate) fn sort_workspace(fields: &[(&str, IntentValue<'_>)]) -> Option<u64> {
        let members = fields.iter().try_fold(0usize, |sum, (_, value)| match value {
            IntentValue::Set(members) => sum.checked_add(members.len()),
            _ => Some(sum),
        })?;
        u64::try_from(members.checked_mul(std::mem::size_of::<&str>())?).ok()
    }

    /// A validated intent whose sort order fits the `reserved` workspace:
    /// refused ([`IntentRefusal::Workspace`]) before any allocation if it
    /// would not, and allocated once, exactly, if it does.
    pub(crate) fn within(fields: &'a [(&'a str, IntentValue<'a>)], reserved: u64) -> Result<Intent<'a>, IntentRefusal> {
        let workspace = Intent::sort_workspace(fields).ok_or(IntentRefusal::Workspace)?;
        if workspace > reserved {
            return Err(IntentRefusal::Workspace);
        }
        let mut sorted = Vec::new();
        sorted.try_reserve_exact(workspace as usize / std::mem::size_of::<&str>()).map_err(|_| IntentRefusal::Workspace)?;
        Intent::sorted_into(fields, sorted)
    }

    /// An intent within exactly its own workspace.
    #[cfg(test)]
    pub(crate) fn new(fields: &'a [(&'a str, IntentValue<'a>)]) -> Result<Intent<'a>, IntentRefusal> {
        Intent::within(fields, Intent::sort_workspace(fields).ok_or(IntentRefusal::Workspace)?)
    }

    fn sorted_into(fields: &'a [(&'a str, IntentValue<'a>)], mut sorted: Vec<&'a str>) -> Result<Intent<'a>, IntentRefusal> {
        let mut length = 0u64;
        for (index, (name, value)) in fields.iter().enumerate() {
            if !field_name(name) || fields[..index].iter().any(|(other, _)| other == name) {
                return Err(IntentRefusal::FieldName);
            }
            let payload = match value {
                IntentValue::Absent => 0,
                IntentValue::Text(text) => text.len() as u64,
                IntentValue::Integer(value) if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(value) => {
                    let mut digits = 0u64;
                    decimal(*value, &mut |part| digits += part.len() as u64);
                    digits
                }
                IntentValue::Integer(_) => return Err(IntentRefusal::Value),
                IntentValue::Boolean(_) => 1,
                IntentValue::List(members) => prefixed(members)?,
                IntentValue::Set(members) => {
                    let start = sorted.len();
                    sorted.extend_from_slice(members);
                    sorted[start..].sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
                    if sorted[start..].windows(2).any(|pair| pair[0] == pair[1]) {
                        return Err(IntentRefusal::SetDuplicate);
                    }
                    prefixed(members)?
                }
                IntentValue::Sentinel(name) if sentinel(name) => name.len() as u64,
                IntentValue::Sha256(digest) if lower_hex(digest, 64) => 64,
                IntentValue::Sentinel(_) | IntentValue::Sha256(_) => return Err(IntentRefusal::Value),
            };
            fits(payload)?;
            length += 4 + name.len() as u64 + 4 + 1 + 4 + payload;
        }
        fits(length)?;
        Ok(Intent { fields, sorted, length })
    }

    /// The bytes of its working state (the sets' sort order).
    pub(crate) fn held_bytes(&self) -> u64 {
        (self.sorted.capacity() * std::mem::size_of::<&str>()) as u64
    }

    /// The canonical encoding's length.
    pub(crate) fn encoded_len(&self) -> u64 {
        self.length
    }

    /// Streams the canonical encoding (`lengthPrefixed(name, tag, payload,
    /// …)` over every field) to `out`.
    fn encode(&self, out: &mut impl FnMut(&[u8])) {
        let mut sets = 0;
        let field = |out: &mut dyn FnMut(&[u8]), bytes: &[u8]| {
            out(&field_length(bytes.len() as u64).to_be_bytes());
            out(bytes);
        };
        let members = |out: &mut dyn FnMut(&[u8]), members: &[&str]| {
            let length: u64 = members.iter().map(|m| 4 + m.len() as u64).sum();
            out(&field_length(length).to_be_bytes());
            for member in members {
                out(&field_length(member.len() as u64).to_be_bytes());
                out(member.as_bytes());
            }
        };
        for (name, value) in self.fields {
            field(out, name.as_bytes());
            match value {
                IntentValue::Absent => {
                    field(out, b"n");
                    field(out, b"");
                }
                IntentValue::Text(text) => {
                    field(out, b"s");
                    field(out, text.as_bytes());
                }
                IntentValue::Integer(value) => {
                    field(out, b"i");
                    let mut digits = [0u8; 20];
                    let mut used = 0;
                    decimal(*value, &mut |part| {
                        digits[used..used + part.len()].copy_from_slice(part);
                        used += part.len();
                    });
                    field(out, &digits[..used]);
                }
                IntentValue::Boolean(value) => {
                    field(out, b"b");
                    field(out, if *value { b"1" } else { b"0" });
                }
                IntentValue::List(list) => {
                    field(out, b"l");
                    members(out, list);
                }
                IntentValue::Set(set) => {
                    field(out, b"u");
                    members(out, &self.sorted[sets..sets + set.len()]);
                    sets += set.len();
                }
                IntentValue::Sentinel(name) => {
                    field(out, b"d");
                    field(out, name.as_bytes());
                }
                IntentValue::Sha256(digest) => {
                    field(out, b"h");
                    field(out, digest.as_bytes());
                }
            }
        }
    }
}

fn prefixed(members: &[&str]) -> Result<u64, IntentRefusal> {
    let mut length = 0u64;
    for member in members {
        fits(member.len() as u64)?;
        length += 4 + member.len() as u64;
    }
    Ok(length)
}

fn fits(length: u64) -> Result<(), IntentRefusal> {
    if length > u64::from(u32::MAX) { Err(IntentRefusal::TooLong) } else { Ok(()) }
}

/// `/^[a-z][a-zA-Z0-9_.]{0,63}$/`.
fn field_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len()) && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.'))
}

/// Whether `bytes` is exactly an encoding `encodeFingerprintFields` produces:
/// length-prefixed (name, tag, payload) triples with valid, unrepeated names
/// and the payload each tag's value form writes (`encodeFingerprintValue`):
/// UTF-8 text, a canonical safe integer, `0` or `1`, a list of UTF-8
/// members, a set of them strictly ascending bytewise, a sentinel or a
/// lowercase SHA-256 digest. Allocates nothing.
fn canonical_intent(bytes: &[u8]) -> bool {
    let mut at = 0;
    while at < bytes.len() {
        let Some((name, payload, next)) = triple(bytes, at) else { return false };
        let (name, tag, payload) = (name, payload.0, payload.1);
        let named = std::str::from_utf8(name).is_ok_and(field_name);
        if !named || repeated(bytes, at, name) {
            return false;
        }
        let text = std::str::from_utf8(payload);
        let valid = match tag {
            b"n" => payload.is_empty(),
            b"s" => text.is_ok(),
            b"b" => payload == b"0" || payload == b"1",
            b"i" => text.is_ok_and(safe_integer),
            b"l" => members(payload, false),
            b"u" => members(payload, true),
            b"d" => text.is_ok_and(sentinel),
            b"h" => text.is_ok_and(|digest| lower_hex(digest, 64)),
            _ => false,
        };
        if !valid {
            return false;
        }
        at = next;
    }
    true
}

/// The length-prefixed field at `at` and where the next one starts.
fn prefixed_at(bytes: &[u8], at: usize) -> Option<(&[u8], usize)> {
    let header: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    let start = at + 4;
    let end = start.checked_add(u32::from_be_bytes(header) as usize)?;
    Some((bytes.get(start..end)?, end))
}

/// The (name, (tag, payload)) triple at `at` and where the next starts.
fn triple(bytes: &[u8], at: usize) -> Option<(&[u8], (&[u8], &[u8]), usize)> {
    let (name, next) = prefixed_at(bytes, at)?;
    let (tag, next) = prefixed_at(bytes, next)?;
    let (payload, next) = prefixed_at(bytes, next)?;
    Some((name, (tag, payload), next))
}

/// Whether a field before `before` is named `name` (field names are few, so
/// the earlier triples are read again instead of being held).
fn repeated(bytes: &[u8], before: usize, name: &[u8]) -> bool {
    let mut at = 0;
    while at < before {
        let Some((other, _, next)) = triple(bytes, at) else { return false };
        if other == name {
            return true;
        }
        at = next;
    }
    false
}

/// A list's or set's members: length-prefixed UTF-8, exactly filling
/// `payload`; a set's strictly ascending bytewise.
fn members(payload: &[u8], set: bool) -> bool {
    let mut at = 0;
    let mut previous: Option<&[u8]> = None;
    while at < payload.len() {
        let Some((member, next)) = prefixed_at(payload, at) else { return false };
        if std::str::from_utf8(member).is_err() || (set && previous.is_some_and(|previous| previous >= member)) {
            return false;
        }
        previous = Some(member);
        at = next;
    }
    true
}

/// `String(n)` of a safe integer: no sign on zero, no leading zero.
fn safe_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" && text == "0" || !digits.starts_with('0'));
    canonical && text.parse::<i64>().is_ok_and(|value| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value))
}

/// `/^[a-z][a-z0-9_.-]{0,63}$/`.
fn sentinel(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

/// A version-1 payload fingerprint: 64 lowercase hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PayloadFingerprint([u8; 32]);

impl PayloadFingerprint {
    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }
}

impl fmt::Debug for PayloadFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PayloadFingerprint({})", self.hex())
    }
}

/// Why a fingerprint could not be computed; the outgoing service throws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FingerprintRefusal {
    UnsupportedVersion,
    OperationType,
    /// Bytes that are not exactly an encoding `encodeFingerprintFields`
    /// produces, or longer than its 32-bit length prefix.
    Canonical,
}

/// The installation's derivation keys, read from the authority's stored
/// pepper and bound to the authority's lifetime. Nothing reads a key or the
/// pepper back out.
pub(crate) struct Security<'h> {
    /// The pepper's stored text: the HMAC key of disabled-mode CSRF and Page
    /// deletion Undo.
    pepper_text: Zeroizing<[u8; 64]>,
    ticket: Zeroizing<[u8; 32]>,
    owner: Zeroizing<[u8; 32]>,
    fingerprint: Zeroizing<[u8; 32]>,
    installation: CryptographicInstallationId,
    /// The reservation that counts these keys: owned by them, so the keys
    /// never outlive the capacity that covers them, on any path.
    _covering: Reservation,
    _authority: PhantomData<&'h AuthenticationAuthority>,
}

impl fmt::Debug for Security<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Security").field("installation", &self.installation).finish_non_exhaustive()
    }
}

impl<'h> Security<'h> {
    /// The keys of a stored pepper, owning `covering`, the reservation that
    /// counts them; `None` (returning the reservation with it) unless it is
    /// the stored form, 64 lowercase hexadecimal digits (which the store's
    /// schema guarantees).
    pub(super) fn derive(stored: &str, covering: Reservation) -> Result<Security<'h>, Reservation> {
        let Some(decoded) = pepper::decoded(stored) else { return Err(covering) };
        Ok(Security::keyed(&decoded, stored, covering))
    }

    fn keyed(decoded: &Zeroizing<[u8; 32]>, stored: &str, covering: Reservation) -> Security<'h> {
        let mut pepper_text = Zeroizing::new([0u8; 64]);
        pepper_text.copy_from_slice(pepper::text_key(stored));
        let key = |info: &[u8]| {
            let mut okm = Zeroizing::new([0u8; 32]);
            secrets::hkdf_sha256(decoded.as_slice(), HKDF_SALT, info, okm.as_mut_slice()).expect("32 bytes are within HKDF-SHA256's output");
            okm
        };
        let mut installation = [0u8; 16];
        secrets::hkdf_sha256(decoded.as_slice(), HKDF_SALT, INFO_INSTALLATION, &mut installation)
            .expect("16 bytes are within HKDF-SHA256's output");
        Security {
            pepper_text,
            ticket: key(INFO_TICKET),
            owner: key(INFO_OWNER),
            fingerprint: key(INFO_FINGERPRINT),
            installation: CryptographicInstallationId(installation),
            _covering: covering,
            _authority: PhantomData,
        }
    }

    /// Unkeyed tests derive without a ledger.
    #[cfg(test)]
    pub(crate) fn derive_uncovered(stored: &str) -> Option<Security<'h>> {
        Security::derive(stored, Reservation::empty(crate::jobs::resources::Class::Ordinary)).ok()
    }

    pub(crate) fn installation_id(&self) -> CryptographicInstallationId {
        self.installation
    }

    /// The disabled-mode CSRF token of `visitor`.
    pub(crate) fn visitor_csrf_token(&self, visitor: Visitor<'_>) -> CsrfToken {
        let mut mac = Mac::keyed(self.pepper_text.as_slice());
        mac.raw(visitor.0.as_bytes());
        CsrfToken::of(&mac.finish())
    }

    /// Whether `submitted` is `visitor`'s disabled-mode CSRF token.
    pub(crate) fn verify_visitor_csrf(&self, visitor: Visitor<'_>, submitted: &str) -> bool {
        submitted_matches(submitted, self.visitor_csrf_token(visitor).as_str())
    }

    /// `noteDeletionHmac`: the pepper's text keys 0xff followed by the
    /// streamed `JSON.stringify` of the tuple `write` produces.
    fn undo_mac(&self, write: impl FnOnce(&mut dyn FnMut(&[u8]))) -> [u8; 32] {
        let mut mac = Mac::keyed(self.pepper_text.as_slice());
        mac.raw(UNDO_DOMAIN);
        write(&mut |bytes| mac.raw(bytes));
        mac.finish()
    }

    /// The Page deletion owner key of `owner`; `None` for a session without
    /// a CSRF secret, which owns no deletion.
    pub(crate) fn page_undo_owner(&self, owner: PageUndoOwner<'_>) -> Option<PageUndoOwnerKey> {
        let (kind, identity) = match owner {
            PageUndoOwner::Session(session) => ("session", session.csrf_secret.expose()),
            PageUndoOwner::Visitor(visitor) => ("browser", visitor.0),
        };
        if identity.is_empty() {
            return None;
        }
        Some(PageUndoOwnerKey(self.undo_mac(|out| {
            out(b"[\"note-deletion-owner\",1,");
            json_string(kind, &mut |b| out(b));
            out(b",");
            json_string(identity, &mut |b| out(b));
            out(b"]");
        })))
    }

    /// The Undo token of `receipt` for its own `owner` (`undoTokenFor`).
    pub(crate) fn page_undo_token(&self, owner: &PageUndoOwnerKey, receipt: &PageUndoReceipt<'_>) -> Result<PageUndoToken, UndoRefusal> {
        if !owner.is(receipt.owner_key) {
            return Err(UndoRefusal::NotOwned);
        }
        Ok(PageUndoToken(self.undo_mac(|out| {
            out(b"[\"note-deletion-undo-token\",1,");
            json_string(receipt.deletion_id, &mut |b| out(b));
            out(b",");
            json_string(receipt.owner_key, &mut |b| out(b));
            out(b",");
            decimal(receipt.note_id, &mut |b| out(b));
            out(b",");
            decimal(receipt.expires_at, &mut |b| out(b));
            out(b"]");
        })))
    }

    /// Whether `submitted` is the Undo token of `owner`'s `receipt`: 64
    /// lowercase hexadecimal digits equal in constant time.
    pub(crate) fn verify_page_undo_token(&self, owner: &PageUndoOwnerKey, receipt: &PageUndoReceipt<'_>, submitted: &str) -> Result<(), UndoRefusal> {
        let expected = self.page_undo_token(owner, receipt)?;
        if lower_hex(submitted, 64) && equal(expected.hex().as_bytes(), submitted.as_bytes()) {
            Ok(())
        } else {
            Err(UndoRefusal::TokenInvalid)
        }
    }

    /// The creation-operation owner key of `owner`; `None` for an identity
    /// longer than 512 UTF-16 code units, for which the outgoing service
    /// resolves no owner.
    pub(crate) fn creation_owner_key(&self, owner: CreationOwner<'_>) -> Option<CreationOwnerKey> {
        let (kind, identity) = match owner {
            CreationOwner::Operator(session) => ("operator", session.operator_username.as_str()),
            CreationOwner::Visitor(visitor) => ("browser", visitor.0),
        };
        if identity.is_empty() || units_within(identity, MAX_OWNER_IDENTITY_UNITS).is_none() {
            return None;
        }
        let mut mac = Mac::keyed(self.owner.as_slice());
        mac.field(OWNER_LABEL);
        mac.field(kind.as_bytes());
        mac.field(identity.as_bytes());
        Some(CreationOwnerKey(hex(&mac.finish())))
    }

    fn ticket_mac(&self, payload: &[u8], owner: &CreationOwnerKey, capability: Capability) -> [u8; 32] {
        let mut mac = Mac::keyed(self.ticket.as_slice());
        mac.field(capability.label());
        mac.field(payload);
        mac.field(owner.0.as_bytes());
        mac.finish()
    }

    /// The deterministic ticket of `identity` for its `owner`
    /// (`signTicket`): `prefix.payload.mac`, the payload `JSON.stringify` of
    /// `[1, installationId, generation, operationId, type, scope, deadline]`.
    pub(crate) fn creation_ticket(&self, owner: &CreationOwnerKey, identity: &TicketIdentity<'_>, capability: Capability) -> CreationTicket {
        // Every validated field is written by JSON.stringify without escapes.
        let payload = format!(
            "[1,\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",{}]",
            self.installation.hex(),
            identity.generation,
            identity.operation_id,
            identity.operation_type,
            identity.target_scope,
            identity.admission_deadline
        );
        let mac = Zeroizing::new(self.ticket_mac(payload.as_bytes(), owner, capability));
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mut text = String::with_capacity(TICKET_TEXT_BYTES);
        text.push_str(capability.prefix());
        text.push('.');
        engine.encode_string(payload.as_bytes(), &mut text);
        text.push('.');
        engine.encode_string(mac.as_slice(), &mut text);
        CreationTicket(text)
    }

    /// `verifyTicket` for `owner`, `operation_type` and `target_scope`,
    /// refusing in its order. The owner is bound into the MAC, not disclosed
    /// in the ticket, so another owner's ticket is indistinguishable from a
    /// forgery. Generation and deadline belong to [`VerifiedTicket::admission`].
    pub(crate) fn verify_creation_ticket(
        &self,
        ticket: &str,
        owner: &CreationOwnerKey,
        operation_type: &str,
        target_scope: &str,
    ) -> Result<VerifiedTicket, TicketRefusal> {
        if ticket.is_empty() || units_within(ticket, MAX_TICKET_UNITS).is_none() {
            return Err(TicketRefusal::Malformed);
        }
        let mut parts = ticket.split('.');
        let (Some(prefix), Some(payload), Some(mac), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(TicketRefusal::Malformed);
        };
        let capability = match prefix {
            TICKET_PREFIX => Capability::Deliver,
            RECOVERY_TICKET_PREFIX => Capability::Verify,
            other if versioned_prefix(other) => return Err(TicketRefusal::UnsupportedVersion),
            _ => return Err(TicketRefusal::Malformed),
        };
        let (Some(payload), Some(mac)) = (base64url(payload), base64url(mac)) else { return Err(TicketRefusal::Malformed) };
        if mac.len() != 32 {
            return Err(TicketRefusal::Malformed);
        }
        let claims = match canonical::ticket_claims(&payload) {
            Decoded::Malformed => return Err(TicketRefusal::Malformed),
            Decoded::UnsupportedVersion => return Err(TicketRefusal::UnsupportedVersion),
            Decoded::Claims(claims) => claims,
        };
        if claims.installation != self.installation.hex() {
            return Err(TicketRefusal::ForeignInstallation);
        }
        if !equal(&self.ticket_mac(&payload, owner, capability), &mac) {
            return Err(TicketRefusal::Invalid);
        }
        if claims.operation_type != operation_type {
            return Err(TicketRefusal::TypeMismatch);
        }
        if claims.target_scope != target_scope {
            return Err(TicketRefusal::ScopeMismatch);
        }
        Ok(VerifiedTicket {
            capability,
            generation: claims.generation.to_owned(),
            operation_id: claims.operation.to_owned(),
            operation_type: claims.operation_type.to_owned(),
            target_scope: claims.target_scope.to_owned(),
            admission_deadline: claims.deadline,
        })
    }

    /// The version-1 payload fingerprint of `intent` for `operation_type`
    /// (`computeFingerprint`).
    pub(crate) fn payload_fingerprint(&self, operation_type: &str, intent: &Intent<'_>) -> Result<PayloadFingerprint, FingerprintRefusal> {
        self.fingerprint_with(FINGERPRINT_VERSION, operation_type, intent)
    }

    /// `fingerprintMatches`: whether a stored fingerprint (its version and
    /// digest) is `intent`'s, in constant time. A stored digest that is not
    /// 64 lowercase hexadecimal digits never matches; a version other than 1
    /// was never issued and is refused.
    pub(crate) fn fingerprint_matches(
        &self,
        stored_version: i64,
        stored: &str,
        operation_type: &str,
        intent: &Intent<'_>,
    ) -> Result<bool, FingerprintRefusal> {
        if !lower_hex(stored, 64) {
            return Ok(false);
        }
        let candidate = self.fingerprint_with(stored_version, operation_type, intent)?;
        Ok(equal(candidate.hex().as_bytes(), stored.as_bytes()))
    }

    /// `computeFingerprint` of a domain's canonical bytes exactly as the
    /// outgoing encoder (`encodeFingerprintFields`) produced them, for the
    /// domains whose intent is still built by the web layer: refused unless
    /// they are such an encoding, so nothing else is ever signed under the
    /// fingerprint key.
    pub(crate) fn canonical_fingerprint(&self, operation_type: &str, canonical: &[u8]) -> Result<PayloadFingerprint, FingerprintRefusal> {
        self.canonical_fingerprint_with(FINGERPRINT_VERSION, operation_type, canonical)
    }

    /// `fingerprintMatches` of canonical bytes, as [`Security::fingerprint_matches`].
    pub(crate) fn canonical_fingerprint_matches(
        &self,
        stored_version: i64,
        stored: &str,
        operation_type: &str,
        canonical: &[u8],
    ) -> Result<bool, FingerprintRefusal> {
        if !lower_hex(stored, 64) {
            return Ok(false);
        }
        let candidate = self.canonical_fingerprint_with(stored_version, operation_type, canonical)?;
        Ok(equal(candidate.hex().as_bytes(), stored.as_bytes()))
    }

    fn canonical_fingerprint_with(&self, version: i64, operation_type: &str, canonical: &[u8]) -> Result<PayloadFingerprint, FingerprintRefusal> {
        if version != FINGERPRINT_VERSION {
            return Err(FingerprintRefusal::UnsupportedVersion);
        }
        if !canonical::operation_type(operation_type) {
            return Err(FingerprintRefusal::OperationType);
        }
        if u32::try_from(canonical.len()).is_err() || !canonical_intent(canonical) {
            return Err(FingerprintRefusal::Canonical);
        }
        let mut mac = Mac::keyed(self.fingerprint.as_slice());
        mac.field(FINGERPRINT_LABEL);
        mac.field(b"1");
        mac.field(operation_type.as_bytes());
        mac.field(canonical);
        Ok(PayloadFingerprint(mac.finish()))
    }

    fn fingerprint_with(&self, version: i64, operation_type: &str, intent: &Intent<'_>) -> Result<PayloadFingerprint, FingerprintRefusal> {
        if version != FINGERPRINT_VERSION {
            return Err(FingerprintRefusal::UnsupportedVersion);
        }
        if !canonical::operation_type(operation_type) {
            return Err(FingerprintRefusal::OperationType);
        }
        let mut mac = Mac::keyed(self.fingerprint.as_slice());
        mac.field(FINGERPRINT_LABEL);
        mac.field(b"1");
        mac.field(operation_type.as_bytes());
        mac.raw(&field_length(intent.encoded_len()).to_be_bytes());
        intent.encode(&mut |bytes| mac.raw(bytes));
        Ok(PayloadFingerprint(mac.finish()))
    }
}

/// `/^cc[or]\d+$/`: a ticket prefix of another version.
fn versioned_prefix(prefix: &str) -> bool {
    let b = prefix.as_bytes();
    b.len() > 3 && b.starts_with(b"cc") && matches!(b[2], b'o' | b'r') && b[3..].iter().all(u8::is_ascii_digit)
}

/// `decodeBase64Url`: non-empty unpadded Base64url that `Buffer` decodes and
/// re-encodes to the same text.
fn base64url(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return None;
    }
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = engine.decode(text).ok()?;
    (engine.encode(&bytes) == text).then_some(bytes)
}
