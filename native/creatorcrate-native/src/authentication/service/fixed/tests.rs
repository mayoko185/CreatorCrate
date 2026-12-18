//! The fixed-purpose receiving interfaces at the authority (NAA-WP5-C-C1):
//! the outgoing values for the fixture pepper (`security::tests::expected`),
//! ownership derived only from the request's own evidence, refusals, and one
//! admitted unit per request.

use std::sync::Arc;

use base64::Engine as _;
use zeroize::Zeroizing;

use super::super::super::security::tests::{VISITOR, expected};
use super::super::super::security::{self, Capability, CreationOwner, TicketIdentity, TicketRefusal, Visitor};
use super::super::super::service_tests::{Harness, PASSWORD, T0, USERNAME, settle, token as session_token};
use super::super::{AuthenticationService, Settings};
use super::*;
use crate::jobs::resources::{Class, Need, Resource};

const GENERATION: &str = "0123456789abcdef0123456789abcdef";
const OPERATION: &str = "00112233445566778899aabbccddeeff";
const NOTE: &str = "notes.page.create";
const SCOPE: &str = "book:12/chapter:3";

fn text(value: &str) -> Zeroizing<String> {
    Zeroizing::new(value.to_owned())
}

fn served(service: &mut AuthenticationService<'_>, request: &FixedRequest) -> FixedAnswer {
    service.fixed_purpose(request).expect("served").expect("derived")
}

fn refused(service: &mut AuthenticationService<'_>, request: &FixedRequest) -> FixedDenied {
    service.fixed_purpose(request).expect("served").expect_err("denied")
}

fn receipt(owner_key: &str) -> Option<Box<ReceiptText>> {
    Some(Box::new(ReceiptText {
        deletion_id: expected::UNDO_DELETION.to_owned(),
        owner_key: owner_key.to_owned(),
        note_id: 1,
        expires_at: 1_800_000_600_000,
    }))
}

fn undo(session: &str, visitor: &str, step: UndoStep, owner_key: Option<&str>, submitted: Option<&str>) -> FixedRequest {
    FixedRequest::PageUndo {
        session: text(session),
        visitor: text(visitor),
        step,
        receipt: owner_key.and_then(receipt),
        submitted: submitted.map(text),
    }
}

/// A: anonymous pre-login CSRF needs no authority and reproduces
/// `deriveCsrfToken`; without a cookie a new secret is minted with its token.
#[test]
fn pre_login_csrf_is_the_outgoing_derivation() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let request = |submitted: Option<&str>| FixedRequest::PreLogin { cookie: text(VISITOR), submitted: submitted.map(text) };
    let FixedAnswer::Csrf { minted: None, token, verified: Some(true) } = served(&mut service, &request(Some(expected::CSRF))) else {
        panic!("its own token")
    };
    assert_eq!(token.as_str(), expected::CSRF);
    let FixedAnswer::Csrf { verified: Some(false), .. } = served(&mut service, &request(Some(&"0".repeat(64)))) else { panic!() };
    let FixedAnswer::Csrf { verified: Some(false), .. } = served(&mut service, &request(Some(""))) else { panic!() };
    let fresh = FixedRequest::PreLogin { cookie: text(""), submitted: Some(text(expected::CSRF)) };
    let FixedAnswer::Csrf { minted: Some(secret), token, verified: Some(false) } = served(&mut service, &fresh) else { panic!() };
    assert_eq!(security::pre_login_csrf_token(secret.expose()).unwrap().as_str(), token.as_str());
    service.close().unwrap();
    settle(authority);
}

/// B: disabled-mode visitor CSRF is keyed by the stored pepper and served
/// only while authentication is disabled.
#[test]
fn visitor_csrf_is_the_outgoing_derivation_in_disabled_mode_only() {
    let h = Harness::new(false);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let request = FixedRequest::Visitor { visitor: text(VISITOR), submitted: Some(text(expected::VISITOR_CSRF)) };
    let FixedAnswer::Csrf { minted: None, token, verified: Some(true) } = served(&mut service, &request) else { panic!() };
    assert_eq!(token.as_str(), expected::VISITOR_CSRF);
    let forged = FixedRequest::Visitor { visitor: text(VISITOR), submitted: Some(text(expected::CSRF)) };
    let FixedAnswer::Csrf { verified: Some(false), .. } = served(&mut service, &forged) else { panic!() };
    let fresh = FixedRequest::Visitor { visitor: text(""), submitted: None };
    let FixedAnswer::Csrf { minted: Some(secret), token, verified: None } = served(&mut service, &fresh) else { panic!() };
    let keys = service.security().unwrap();
    assert_eq!(keys.visitor_csrf_token(Visitor::new(secret.expose()).unwrap()).as_str(), token.as_str());
    drop(keys);
    service.close().unwrap();
    settle(authority);

    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert_eq!(refused(&mut service, &request), FixedDenied::Mode);
    service.close().unwrap();
    settle(authority);
}

/// C: Page deletion Undo derives the owner only from the request's own
/// session (enabled) or visitor (disabled), and issues or verifies a token
/// only for a receipt that owner holds.
#[test]
fn page_undo_ownership_and_tokens_follow_the_requests_own_owner() {
    let h = Harness::new(false);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let FixedAnswer::UndoOwner { owner_key } = served(&mut service, &undo("", VISITOR, UndoStep::Owner, None, None)) else { panic!() };
    assert_eq!(owner_key, expected::UNDO_BROWSER);
    let FixedAnswer::UndoToken { token } = served(&mut service, &undo("", VISITOR, UndoStep::Token, Some(&owner_key), None)) else {
        panic!()
    };
    assert_eq!(served(&mut service, &undo("", VISITOR, UndoStep::Verify, Some(&owner_key), Some(&token))).is_undo_verified(), true);
    // Another owner's receipt, a forged token, a malformed receipt, no owner.
    let other = expected::UNDO_SESSION;
    assert_eq!(refused(&mut service, &undo("", VISITOR, UndoStep::Token, Some(other), None)), FixedDenied::Undo);
    assert_eq!(refused(&mut service, &undo("", VISITOR, UndoStep::Verify, Some(&owner_key), Some(&"0".repeat(64)))), FixedDenied::Undo);
    assert_eq!(refused(&mut service, &undo("", VISITOR, UndoStep::Token, Some("not-hex"), None)), FixedDenied::Receipt);
    assert_eq!(refused(&mut service, &undo("", "", UndoStep::Owner, None, None)), FixedDenied::Owner);
    // A session cookie establishes nothing while authentication is disabled.
    assert_eq!(refused(&mut service, &undo("a-session", "", UndoStep::Owner, None, None)), FixedDenied::Owner);
    service.close().unwrap();
    settle(authority);

    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let issued = session_token(h.login(&mut service, USERNAME, PASSWORD));
    let resolved = service.resolve_session(&issued).unwrap().unwrap();
    let keys = service.security().unwrap();
    let expected_owner = keys.page_undo_owner(security::PageUndoOwner::Session(&resolved)).unwrap().hex();
    drop(keys);
    let FixedAnswer::UndoOwner { owner_key } = served(&mut service, &undo(&issued, VISITOR, UndoStep::Owner, None, None)) else { panic!() };
    assert_eq!(owner_key, expected_owner, "the session, never the visitor");
    assert_eq!(refused(&mut service, &undo("", VISITOR, UndoStep::Owner, None, None)), FixedDenied::Unauthenticated);
    assert_eq!(refused(&mut service, &undo("forged", "", UndoStep::Owner, None, None)), FixedDenied::Unauthenticated);
    assert_eq!(refused(&mut service, &undo(&issued, "", UndoStep::Token, Some(expected::UNDO_BROWSER), None)), FixedDenied::Undo);
    service.close().unwrap();
    settle(authority);
}

/// D: creation ownership, installation identity, ticket verification for
/// the requester's own owner key (original and recovery), and canonical
/// fingerprints, all as the outgoing service derives them.
#[test]
fn creation_security_follows_the_requests_own_owner_and_the_outgoing_service() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let issued = session_token(h.login(&mut service, USERNAME, PASSWORD));
    let owner_request = |session: &str, visitor: &str| FixedRequest::CreationOwner { session: text(session), visitor: text(visitor) };
    let FixedAnswer::CreationOwner { owner_key, installation_id } = served(&mut service, &owner_request(&issued, VISITOR)) else { panic!() };
    assert_eq!(owner_key, expected::OPERATOR, "the operator's key: signing in again recovers it");
    assert_eq!(installation_id, expected::INSTALLATION);
    assert_eq!(refused(&mut service, &owner_request("", VISITOR)), FixedDenied::Unauthenticated);

    let keys = service.security().unwrap();
    let resolved = service.resolve_session(&issued).unwrap().unwrap();
    let operator = keys.creation_owner_key(CreationOwner::Operator(&resolved)).unwrap();
    let browser = keys.creation_owner_key(CreationOwner::Visitor(Visitor::new(VISITOR).unwrap())).unwrap();
    let deadline = T0 + 60_000;
    let identity = TicketIdentity::new(GENERATION, OPERATION, NOTE, SCOPE, deadline).unwrap();
    let original = keys.creation_ticket(&operator, &identity, Capability::Deliver);
    let recovery = keys.creation_ticket(&operator, &identity, Capability::Verify);
    let foreign = keys.creation_ticket(&browser, &identity, Capability::Deliver);
    drop(keys);
    let verify = |ticket: &str, purpose: TicketPurpose| FixedRequest::VerifyTicket {
        session: text(&issued),
        visitor: text(""),
        ticket: text(ticket),
        operation_type: NOTE.to_owned(),
        target_scope: SCOPE.to_owned(),
        purpose,
    };
    let admit = |generation: &str| TicketPurpose::Admit { generation: generation.to_owned() };
    let FixedAnswer::TicketVerified { claims, owner_key, .. } = served(&mut service, &verify(original.as_str(), admit(GENERATION))) else {
        panic!()
    };
    assert_eq!((claims.capability(), claims.operation_id(), claims.admission_deadline()), (Capability::Deliver, OPERATION, deadline));
    assert_eq!(owner_key, expected::OPERATOR);
    let FixedAnswer::TicketVerified { claims, .. } = served(&mut service, &verify(recovery.as_str(), TicketPurpose::Recover)) else { panic!() };
    assert_eq!(claims.capability(), Capability::Verify);
    for (ticket, purpose, refusal) in [
        (recovery.as_str(), admit(GENERATION), TicketRefusal::VerifyOnly),
        (original.as_str(), admit(&"f".repeat(32)), TicketRefusal::GenerationFenced),
        (foreign.as_str(), TicketPurpose::Recover, TicketRefusal::Invalid),
        ("cco1.forged.ticket", TicketPurpose::Recover, TicketRefusal::Malformed),
    ] {
        assert_eq!(refused(&mut service, &verify(ticket, purpose)), FixedDenied::Ticket(refusal));
    }
    h.at(deadline);
    assert_eq!(refused(&mut service, &verify(original.as_str(), admit(GENERATION))), FixedDenied::Ticket(TicketRefusal::AdmissionExpired));

    let canonical = |bytes: &[u8]| text(&base64::engine::general_purpose::STANDARD.encode(bytes));
    let node_canonical: Vec<u8> =
        (0..expected::CANONICAL.len()).step_by(2).map(|at| u8::from_str_radix(&expected::CANONICAL[at..at + 2], 16).unwrap()).collect();
    let fingerprint = |bytes: &[u8], stored: Option<(i64, &str)>| FixedRequest::Fingerprint {
        operation_type: NOTE.to_owned(),
        canonical: canonical(bytes),
        stored: stored.map(|(version, digest)| (version, digest.to_owned())),
    };
    let FixedAnswer::Fingerprint { digest } = served(&mut service, &fingerprint(&node_canonical, None)) else { panic!() };
    assert_eq!(digest, expected::FINGERPRINT);
    let FixedAnswer::FingerprintMatch { matches: true } = served(&mut service, &fingerprint(&node_canonical, Some((1, expected::FINGERPRINT)))) else {
        panic!()
    };
    let FixedAnswer::FingerprintMatch { matches: false } = served(&mut service, &fingerprint(&node_canonical, Some((1, &"0".repeat(64))))) else {
        panic!()
    };
    let mut altered = node_canonical.clone();
    altered.push(0);
    assert_eq!(refused(&mut service, &fingerprint(&altered, None)), FixedDenied::Fingerprint(FingerprintRefusal::Canonical));
    let not_base64 = FixedRequest::Fingerprint { operation_type: NOTE.to_owned(), canonical: text("@@@@"), stored: None };
    assert_eq!(refused(&mut service, &not_base64), FixedDenied::Fingerprint(FingerprintRefusal::Canonical));
    service.close().unwrap();
    settle(authority);

    // Disabled: the visitor owns its operations; neither mode falls back.
    let h = Harness::new(false);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let FixedAnswer::CreationOwner { owner_key, .. } = served(&mut service, &owner_request("a-session", VISITOR)) else { panic!() };
    assert_eq!(owner_key, browser.as_str());
    assert_eq!(refused(&mut service, &owner_request("a-session", "")), FixedDenied::Owner);
    service.close().unwrap();
    settle(authority);
}

/// One admitted unit covers a fixed-purpose request, which reserves no
/// other, and stays with its answer.
#[test]
fn a_fixed_purpose_request_is_one_admitted_unit() {
    let h = Harness::new(true);
    let authority = h.authority();
    let ledger = Arc::clone(authority.ledger());
    let mut service = h.service(&authority, Settings::default());
    let issued = session_token(h.login(&mut service, USERNAME, PASSWORD));
    let before = ledger.in_use(Resource::Authentication);
    let input = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 1 << 16))]).unwrap();
    let mut held = Vec::new();
    while let Ok(unit) = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 0))]) {
        held.push(unit);
    }
    service.admit_input(input);
    let request = FixedRequest::CreationOwner { session: text(&issued), visitor: text("") };
    assert!(matches!(served(&mut service, &request), FixedAnswer::CreationOwner { .. }));
    let retained = service.take_input().expect("kept with the answer");
    assert_eq!(retained.holds(Resource::Authentication), Need::new(1, 1 << 16));
    drop((retained, held));
    assert_eq!(ledger.in_use(Resource::Authentication), before);
    service.close().unwrap();
    settle(authority);
}

impl FixedAnswer {
    fn is_undo_verified(&self) -> bool {
        matches!(self, FixedAnswer::UndoVerified)
    }
}
