//! Fixed-purpose native security receiving (NAA-WP5-C-C1; WP5-D02,
//! NAA-D10): the outgoing web layer's browser security and application
//! ownership derivations, each served as one typed request of a closed set
//! ([`FixedRequest`]) over the correlated authentication communication.
//!
//! **Authority.** Every identity that carries ownership is derived here from
//! the request's own evidence, never taken from it: the session cookie is
//! resolved when authentication is enabled, the visitor cookie stands for the
//! browser when it is disabled, and neither falls back to the other. A
//! derivation reports only values the outgoing implementation already shows
//! the browser or stores (tokens, owner keys, the public installation
//! identifier, verified claims, fingerprints). None of them is an
//! authorization: protected work is still admitted only under its own
//! request-bound [`Authorization`](super::super::admission::Authorization).
//! There is no general MAC or key derivation, no caller-chosen key, label or
//! domain, and no accessor for the pepper, the session signing secret or a
//! session's CSRF secret.
//!
//! **Not here.** Original and recovery creation ticket issuance: their
//! eligibility is the creation ledger's, which this authority does not read,
//! so a ticket is signed only for a ledger decision the issuance job hands
//! over ([`super::ticket`], `crate::issuance`), never as a fixed-purpose
//! derivation; signing without it would manufacture creation authority.
//!
//! **Ownership (F02).** One request is one admitted operation: its command's
//! Authentication unit, topped up once to its whole working need, covers the
//! mode read, the keys, the session's resolution and every derivation; the
//! retained answer keeps the unit and the bytes its result holds until the
//! request is released.

#[cfg(test)]
mod tests;

use std::fmt;

use base64::Engine as _;
use zeroize::Zeroizing;

use super::{
    AuthenticationService, OPERATION_BYTES, ResolvedSession, ServiceError, Sizes, total, times,
};
use super::super::secrets::{RandomError, SecretText};
use super::super::security::{
    self, Capability, CreationOwner, CreationOwnerKey, CsrfToken, FingerprintRefusal, PageUndoOwner, PageUndoReceipt, TicketRefusal,
    UndoRefusal, VerifiedTicket, Visitor,
};
use crate::jobs::resources::{Need, Reservation, Resource};
use crate::specification::ALLOCATION_OVERHEAD;

/// Which Page deletion Undo derivation a request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoStep {
    /// The requester's owner key, which a deletion receipt stores.
    Owner,
    /// The Undo token of a receipt the requester owns.
    Token,
    /// Whether a submitted token is that of a receipt the requester owns.
    Verify,
}

/// A deletion receipt's immutable identity, as the web layer read it from
/// its receipt (`note_deletion_snapshots`).
#[derive(Debug)]
pub(crate) struct ReceiptText {
    pub(crate) deletion_id: String,
    pub(crate) owner_key: String,
    pub(crate) note_id: i64,
    pub(crate) expires_at: i64,
}

/// A ticket verification's purpose (`verifyTicket`).
#[derive(Debug)]
pub(crate) enum TicketPurpose {
    /// A first admission, in the application's current creation generation
    /// as its ledger reports it.
    Admit { generation: String },
    /// Status, replay or historical evidence: any generation.
    Recover,
}

/// One fixed-purpose request: its evidence (each an absent value empty) and
/// its non-sensitive inputs. Nothing here is trusted.
pub(crate) enum FixedRequest {
    /// Anonymous pre-login CSRF (`generateAnonCsrf`, `verifyAnonCsrf`): the
    /// `cc_csrf` cookie secret, or a new one when there is none.
    PreLogin { cookie: Zeroizing<String>, submitted: Option<Zeroizing<String>> },
    /// Disabled-mode visitor CSRF (`deriveDisabledModeCsrfToken`): the
    /// visitor cookie, or a new visitor secret when there is none.
    Visitor { visitor: Zeroizing<String>, submitted: Option<Zeroizing<String>> },
    /// Page deletion Undo (`noteDeletionHmac`).
    PageUndo {
        session: Zeroizing<String>,
        visitor: Zeroizing<String>,
        step: UndoStep,
        receipt: Option<Box<ReceiptText>>,
        submitted: Option<Zeroizing<String>>,
    },
    /// The creation-operation owner key and installation identity.
    CreationOwner { session: Zeroizing<String>, visitor: Zeroizing<String> },
    /// `verifyTicket` for the requester's own owner key.
    VerifyTicket {
        session: Zeroizing<String>,
        visitor: Zeroizing<String>,
        ticket: Zeroizing<String>,
        operation_type: String,
        target_scope: String,
        purpose: TicketPurpose,
    },
    /// `computeFingerprint` or `fingerprintMatches` of a domain's canonical
    /// bytes.
    /// The canonical bytes travel as their standard Base64 text.
    Fingerprint { operation_type: String, canonical: Zeroizing<String>, stored: Option<(i64, String)> },
}

impl FixedRequest {
    /// What serving it allocates beyond the fixed working bytes: the
    /// decoded canonical bytes of a fingerprint, at most its text's length.
    fn transient_bytes(&self) -> u64 {
        match self {
            FixedRequest::Fingerprint { canonical, .. } => canonical.len() as u64 + ALLOCATION_OVERHEAD,
            _ => 0,
        }
    }

    /// The bytes its owned texts and holders hold, allocation overhead
    /// included.
    pub(crate) fn held_bytes(&self) -> u64 {
        let text = |text: &Zeroizing<String>| text.capacity() as u64;
        let optional = |text: &Option<Zeroizing<String>>| text.as_ref().map_or(0, |text| text.capacity() as u64);
        let plain = |text: &String| text.capacity() as u64;
        match self {
            FixedRequest::PreLogin { cookie, submitted } => text(cookie) + optional(submitted),
            FixedRequest::Visitor { visitor, submitted } => text(visitor) + optional(submitted),
            FixedRequest::PageUndo { session, visitor, receipt, submitted, .. } => {
                let receipt = receipt.as_deref().map_or(0, |receipt| {
                    size_of::<ReceiptText>() as u64 + ALLOCATION_OVERHEAD + plain(&receipt.deletion_id) + plain(&receipt.owner_key)
                });
                text(session) + text(visitor) + optional(submitted) + receipt
            }
            FixedRequest::CreationOwner { session, visitor } => text(session) + text(visitor),
            FixedRequest::VerifyTicket { session, visitor, ticket, operation_type, target_scope, purpose } => {
                let generation = match purpose {
                    TicketPurpose::Admit { generation } => plain(generation),
                    TicketPurpose::Recover => 0,
                };
                text(session) + text(visitor) + text(ticket) + plain(operation_type) + plain(target_scope) + generation
            }
            FixedRequest::Fingerprint { operation_type, canonical, stored } => {
                plain(operation_type) + text(canonical) + stored.as_ref().map_or(0, |(_, digest)| plain(digest))
            }
        }
    }
}

/// What a fixed-purpose request derived.
pub(crate) enum FixedAnswer {
    /// A CSRF form token; with the cookie secret minted for it when the
    /// browser had none, and whether a submitted token was its own.
    Csrf { minted: Option<SecretText>, token: CsrfToken, verified: Option<bool> },
    UndoOwner { owner_key: String },
    UndoToken { token: String },
    UndoVerified,
    CreationOwner { owner_key: String, installation_id: String },
    TicketVerified { claims: VerifiedTicket, owner_key: String, installation_id: String },
    Fingerprint { digest: String },
    FingerprintMatch { matches: bool },
}

// Only which derivation answered: tokens, keys and claims are never logged.
impl fmt::Debug for FixedAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            FixedAnswer::Csrf { .. } => "Csrf",
            FixedAnswer::UndoOwner { .. } => "UndoOwner",
            FixedAnswer::UndoToken { .. } => "UndoToken",
            FixedAnswer::UndoVerified => "UndoVerified",
            FixedAnswer::CreationOwner { .. } => "CreationOwner",
            FixedAnswer::TicketVerified { .. } => "TicketVerified",
            FixedAnswer::Fingerprint { .. } => "Fingerprint",
            FixedAnswer::FingerprintMatch { .. } => "FingerprintMatch",
        };
        write!(f, "FixedAnswer::{name}(..)")
    }
}

/// The most a [`FixedAnswer`] holds beside itself: a ticket's verified
/// claims (within the ticket format's bound) or two hexadecimal texts or a
/// minted secret and a token, each with its allocation overhead.
pub(crate) const ANSWER_BYTES: u64 = size_of::<FixedAnswer>() as u64
    + ALLOCATION_OVERHEAD
    + security::TICKET_TEXT_BYTES as u64
    + 6 * (64 + ALLOCATION_OVERHEAD);

/// The transient allocations of one request beyond its reads and its keys:
/// a ticket's decoded payload, the derived owner key, CSRF, Undo,
/// installation and fingerprint texts compared, each with its overhead.
const WORKING_BYTES: u64 = 2 * (security::TICKET_TEXT_BYTES as u64) + 8 * (64 + ALLOCATION_OVERHEAD);

/// Why a fixed-purpose request derived nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixedDenied {
    /// The derivation belongs to the other authentication mode.
    Mode,
    /// Authentication is enabled and the evidence names no valid session.
    Unauthenticated,
    /// No owner resolves for the requester (`null` in the outgoing modules).
    Owner,
    /// The receipt is not the requester's or the token is not its own: the
    /// outgoing service reports both as `UNDO_UNAVAILABLE`.
    Undo,
    /// The receipt's identity is not one a receipt can hold.
    Receipt,
    Ticket(TicketRefusal),
    Fingerprint(FingerprintRefusal),
}

impl FixedDenied {
    pub(crate) fn code(self) -> &'static str {
        match self {
            FixedDenied::Mode => "mode_mismatch",
            FixedDenied::Unauthenticated => "unauthenticated",
            FixedDenied::Owner => "owner_unresolved",
            FixedDenied::Undo => "undo_unavailable",
            FixedDenied::Receipt => "receipt_invalid",
            FixedDenied::Ticket(refusal) => refusal.code(),
            FixedDenied::Fingerprint(FingerprintRefusal::UnsupportedVersion) => "fingerprint_version_unsupported",
            FixedDenied::Fingerprint(FingerprintRefusal::OperationType) => "operation_type_invalid",
            FixedDenied::Fingerprint(FingerprintRefusal::Canonical) => "canonical_invalid",
        }
    }
}

/// Whose ownership a request derives: its resolved session or its visitor.
enum Requester<'e> {
    Operator(ResolvedSession),
    Visitor(Visitor<'e>),
}

impl<'h> AuthenticationService<'h> {
    /// Serves one fixed-purpose request (see the module documentation).
    pub(crate) fn fixed_purpose(&mut self, request: &FixedRequest) -> Result<Result<FixedAnswer, FixedDenied>, ServiceError> {
        // Pre-login CSRF needs neither the authority's state nor its keys.
        if let FixedRequest::PreLogin { cookie, submitted } = request {
            return pre_login(cookie, submitted.as_deref().map(|text| text.as_str())).map_err(ServiceError::Random);
        }
        self.admit()?;
        self.ensure_ready()?;
        self.operational.clone()?;
        let sizes = self.sizes()?;
        let admitted = self.input.as_ref().map(|input| input.holds(Resource::Authentication).bytes);
        let working = total(&[
            times(2, sizes.authority_bytes()),
            times(2, sizes.session_bytes()),
            OPERATION_BYTES,
            security::SECURITY_BYTES,
            WORKING_BYTES,
            request.transient_bytes(),
        ])?;
        let mut parent = self.reserve_parent(admitted.unwrap_or(0).saturating_add(working), false, Need::default())?;
        let answered = self.fixed_within(request, sizes, &mut parent);
        match admitted {
            Some(retained) => {
                let excess = parent.holds(Resource::Authentication).bytes.saturating_sub(retained);
                drop(parent.split(Resource::Authentication, Need::new(0, excess)));
                self.input = Some(parent);
            }
            None => drop(parent),
        }
        answered
    }

    fn fixed_within(
        &mut self,
        request: &FixedRequest,
        sizes: Sizes,
        parent: &mut Reservation,
    ) -> Result<Result<FixedAnswer, FixedDenied>, ServiceError> {
        let enabled = self.read_enabled(sizes)?;
        let covering = parent
            .split(Resource::Authentication, Need::new(0, security::SECURITY_BYTES))
            .map_err(|_| ServiceError::Capacity { resource: Resource::Authentication, never: true })?;
        let keys = self.derive_security(sizes, covering)?;
        match request {
            FixedRequest::PreLogin { .. } => unreachable!("served without the authority"),
            FixedRequest::Visitor { visitor, submitted } => {
                // The outgoing disabled-mode middleware exists only while
                // authentication is disabled.
                if enabled {
                    return Ok(Err(FixedDenied::Mode));
                }
                let (minted, token) = match Visitor::new(visitor) {
                    Some(visitor) => (None, keys.visitor_csrf_token(visitor)),
                    None => {
                        let minted = Visitor::mint().map_err(ServiceError::Random)?;
                        let token = keys.visitor_csrf_token(Visitor::new(minted.expose()).expect("a minted secret is never empty"));
                        (Some(minted), token)
                    }
                };
                let verified = submitted.as_deref().map(|submitted| match (&minted, Visitor::new(visitor)) {
                    (None, Some(visitor)) => keys.verify_visitor_csrf(visitor, submitted),
                    _ => false,
                });
                Ok(Ok(FixedAnswer::Csrf { minted, token, verified }))
            }
            FixedRequest::PageUndo { session, visitor, step, receipt, submitted } => {
                let requester = match self.requester(enabled, session, visitor, sizes)? {
                    Ok(requester) => requester,
                    Err(denied) => return Ok(Err(denied)),
                };
                let owner = match &requester {
                    Requester::Operator(session) => keys.page_undo_owner(PageUndoOwner::Session(session)),
                    Requester::Visitor(visitor) => keys.page_undo_owner(PageUndoOwner::Visitor(*visitor)),
                };
                let Some(owner) = owner else { return Ok(Err(FixedDenied::Owner)) };
                if *step == UndoStep::Owner {
                    return Ok(Ok(FixedAnswer::UndoOwner { owner_key: owner.hex() }));
                }
                let receipt = receipt.as_deref().and_then(|receipt| {
                    PageUndoReceipt::new(&receipt.deletion_id, &receipt.owner_key, receipt.note_id, receipt.expires_at)
                });
                let Some(receipt) = receipt else { return Ok(Err(FixedDenied::Receipt)) };
                let undo = |refusal: UndoRefusal| match refusal {
                    UndoRefusal::NotOwned | UndoRefusal::TokenInvalid => FixedDenied::Undo,
                };
                Ok(match (step, submitted) {
                    (UndoStep::Token, _) => keys
                        .page_undo_token(&owner, &receipt)
                        .map(|token| FixedAnswer::UndoToken { token: token.hex() })
                        .map_err(undo),
                    (UndoStep::Verify, Some(submitted)) => {
                        keys.verify_page_undo_token(&owner, &receipt, submitted).map(|()| FixedAnswer::UndoVerified).map_err(undo)
                    }
                    (UndoStep::Verify, None) => Err(FixedDenied::Undo),
                    (UndoStep::Owner, _) => unreachable!("answered above"),
                })
            }
            FixedRequest::CreationOwner { session, visitor } => {
                let owner = match self.creation_owner(&keys, enabled, session, visitor, sizes)? {
                    Ok(owner) => owner,
                    Err(denied) => return Ok(Err(denied)),
                };
                let installation_id = keys.installation_id().hex();
                Ok(Ok(FixedAnswer::CreationOwner { owner_key: owner.as_str().to_owned(), installation_id }))
            }
            FixedRequest::VerifyTicket { session, visitor, ticket, operation_type, target_scope, purpose } => {
                let owner = match self.creation_owner(&keys, enabled, session, visitor, sizes)? {
                    Ok(owner) => owner,
                    Err(denied) => return Ok(Err(denied)),
                };
                let claims = match keys.verify_creation_ticket(ticket, &owner, operation_type, target_scope) {
                    Ok(claims) => claims,
                    Err(refusal) => return Ok(Err(FixedDenied::Ticket(refusal))),
                };
                if let TicketPurpose::Admit { generation } = purpose
                    && let Err(refusal) = claims.admission(generation, self.now())
                {
                    return Ok(Err(FixedDenied::Ticket(refusal)));
                }
                let installation_id = keys.installation_id().hex();
                Ok(Ok(FixedAnswer::TicketVerified { claims, owner_key: owner.as_str().to_owned(), installation_id }))
            }
            FixedRequest::Fingerprint { operation_type, canonical, stored } => {
                let Ok(canonical) = base64::engine::general_purpose::STANDARD.decode(canonical.as_bytes()).map(Zeroizing::new) else {
                    return Ok(Err(FixedDenied::Fingerprint(FingerprintRefusal::Canonical)));
                };
                Ok(match stored {
                None => keys
                    .canonical_fingerprint(operation_type, &canonical)
                    .map(|fingerprint| FixedAnswer::Fingerprint { digest: fingerprint.hex() })
                    .map_err(FixedDenied::Fingerprint),
                Some((version, digest)) => keys
                    .canonical_fingerprint_matches(*version, digest, operation_type, &canonical)
                    .map(|matches| FixedAnswer::FingerprintMatch { matches })
                    .map_err(FixedDenied::Fingerprint),
                })
            }
        }
    }

    /// The requester its own evidence establishes: the resolved session
    /// when authentication is enabled, the visitor when it is disabled.
    fn requester<'e>(
        &mut self,
        enabled: bool,
        session: &str,
        visitor: &'e str,
        sizes: Sizes,
    ) -> Result<Result<Requester<'e>, FixedDenied>, ServiceError> {
        if !enabled {
            return Ok(Visitor::new(visitor).map(Requester::Visitor).ok_or(FixedDenied::Owner));
        }
        if !self.authority.state.borrow().admitting {
            return Err(ServiceError::AdmissionClosed);
        }
        if session.is_empty() {
            return Ok(Err(FixedDenied::Unauthenticated));
        }
        self.prepare_resolution()?;
        Ok(self.resolve_within(session, sizes)?.map(Requester::Operator).ok_or(FixedDenied::Unauthenticated))
    }

    /// The creation-operation owner key the request's evidence derives.
    fn creation_owner(
        &mut self,
        keys: &security::Security<'h>,
        enabled: bool,
        session: &str,
        visitor: &str,
        sizes: Sizes,
    ) -> Result<Result<CreationOwnerKey, FixedDenied>, ServiceError> {
        let requester = match self.requester(enabled, session, visitor, sizes)? {
            Ok(requester) => requester,
            Err(denied) => return Ok(Err(denied)),
        };
        let owner = match &requester {
            Requester::Operator(session) => keys.creation_owner_key(CreationOwner::Operator(session)),
            Requester::Visitor(visitor) => keys.creation_owner_key(CreationOwner::Visitor(*visitor)),
        };
        Ok(owner.ok_or(FixedDenied::Owner))
    }
}

/// Pre-login CSRF: the cookie secret's token, or a new secret and its token.
fn pre_login(cookie: &str, submitted: Option<&str>) -> Result<Result<FixedAnswer, FixedDenied>, RandomError> {
    let (minted, token) = match security::pre_login_csrf_token(cookie) {
        Some(token) => (None, token),
        None => {
            let (secret, token) = security::pre_login_csrf()?;
            (Some(secret), token)
        }
    };
    let verified = submitted.map(|submitted| minted.is_none() && security::verify_pre_login_csrf(submitted, cookie));
    Ok(Ok(FixedAnswer::Csrf { minted, token, verified }))
}

impl FixedAnswer {
    /// The ticket's capability as its claims name it.
    pub(crate) fn capability_name(capability: Capability) -> &'static str {
        match capability {
            Capability::Deliver => "deliver",
            Capability::Verify => "verify",
        }
    }
}
