//! Request-bound authorization at the authority, and its definitive order
//! against every revoking security transition (NAA-WP5-C).

use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use zeroize::Zeroizing;

use super::super::super::security::{self, Capability, CreationOwner, TicketIdentity, Visitor};
use super::super::super::service::{
    AuthenticationService, Completion, CreationEvidence, DISABLED_CATEGORY_CREATION, Denied, Evidence, Settings,
};
use super::super::super::service_tests::{
    Harness, NEW_PASSWORD, PASSWORD, T0, USERNAME, accepted, complete, session, settle, text, token,
};
use super::super::{Action, Authorization, Binding, CreationBinding, CreationParts, Gate, Principal, Refused, Target};
use crate::jobs::resources::{Class, Need, Reservation, Resource};

const VISITOR: &str = "kYv3Qm0_pX-2eL9tB7wN4rC1sD6fG8hJ0kL2mN4pQ5s";
const GENERATION: &str = "00112233445566778899aabbccddeeff";
const OPERATION: &str = "ffeeddccbbaa99887766554433221100";
const SCOPE: &str = "project:7:asset-categories";
const DEADLINE: i64 = T0 + 60_000;

/// New work of submission 1: a state change.
fn for_write() -> Binding {
    Binding::of(Action::JobSubmit, &Target::Submission { submission: 1, kind: Some("convert_create"), project: Some("p") })
}

/// Job 1's status: a read.
fn for_read() -> Binding {
    Binding::of(Action::JobQuery, &Target::Job(1))
}

/// Job 1's authorizing page: what a keyed creation is accepted by.
fn for_proceed() -> Binding {
    Binding::of(Action::JobProceed, &Target::Job(1))
}

fn evidence(session: &str, visitor: &str, csrf: &str, binding: Binding) -> Evidence {
    Evidence {
        session: Zeroizing::new(session.to_owned()),
        visitor: Zeroizing::new(visitor.to_owned()),
        csrf: Zeroizing::new(csrf.to_owned()),
        binding,
        creation: None,
    }
}

fn authorized(service: &mut AuthenticationService<'_>, evidence: &Evidence) -> Authorization {
    service.authorize(evidence).expect("served").expect("authorized")
}

fn denied(service: &mut AuthenticationService<'_>, evidence: &Evidence) -> Denied {
    service.authorize(evidence).expect("served").expect_err("denied")
}

/// The session token's own CSRF token, as the web layer shows it.
fn csrf_of(service: &mut AuthenticationService<'_>, token: &str) -> String {
    let resolved = service.resolve_session(token).unwrap().expect("a valid session");
    security::session_csrf_token(&resolved).unwrap().as_str().to_owned()
}

fn admits(gate: &Gate, authorization: Authorization, presented: Binding) -> Result<Principal, Refused> {
    gate.admit(authorization, presented).map(|admitted| admitted.principal())
}

#[test]
fn an_operator_request_is_authorized_by_its_own_session_and_csrf() {
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let one = token(h.login(&mut service, USERNAME, PASSWORD));
    let two = token(h.login(&mut service, USERNAME, PASSWORD));
    let csrf = csrf_of(&mut service, &one);

    let write = authorized(&mut service, &evidence(&one, "", &csrf, for_write()));
    assert_eq!(admits(&gate, write, for_write()), Ok(Principal::Operator));
    // A read needs no CSRF; a reading authority admits no state change.
    let reading = authorized(&mut service, &evidence(&one, "", "", for_read()));
    assert_eq!(admits(&gate, reading, for_write()), Err(Refused::Mismatch));

    // Missing or invalid authority.
    assert_eq!(denied(&mut service, &evidence("", "", &csrf, for_write())), Denied::Unauthenticated);
    assert_eq!(denied(&mut service, &evidence("not-a-session", "", &csrf, for_read())), Denied::Unauthenticated);
    // Incorrect CSRF: another session's, a disabled-mode visitor's, none, and
    // a malformed non-ASCII token of the right length (refused, never thrown).
    assert_eq!(denied(&mut service, &evidence(&two, "", &csrf, for_write())), Denied::Csrf);
    assert_eq!(denied(&mut service, &evidence(&one, VISITOR, "", for_write())), Denied::Csrf);
    let non_ascii: String = std::iter::repeat_n('é', csrf.chars().count() / 2).collect();
    assert_eq!(denied(&mut service, &evidence(&one, "", &non_ascii, for_write())), Denied::Csrf);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn a_disabled_mode_visitor_is_authorized_by_its_own_cookie_bound_csrf() {
    let h = Harness::new(false);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let visitor_csrf = service.security().unwrap().visitor_csrf_token(Visitor::new(VISITOR).unwrap()).as_str().to_owned();

    let write = authorized(&mut service, &evidence("", VISITOR, &visitor_csrf, for_write()));
    assert_eq!(admits(&gate, write, for_write()), Ok(Principal::Visitor));
    // Every visitor reads; a state change needs its own visitor's token.
    let read = authorized(&mut service, &evidence("", "", "", for_read()));
    assert_eq!(admits(&gate, read, for_read()), Ok(Principal::Visitor));
    let other = "x".repeat(VISITOR.len());
    assert_eq!(denied(&mut service, &evidence("", &other, &visitor_csrf, for_write())), Denied::Csrf);
    assert_eq!(denied(&mut service, &evidence("", "", &visitor_csrf, for_write())), Denied::Csrf);
    assert_eq!(denied(&mut service, &evidence("", VISITOR, "", for_write())), Denied::Csrf);
    // A session token means nothing while authentication is disabled.
    assert_eq!(denied(&mut service, &evidence("anything", "", "", for_write())), Denied::Csrf);
    service.close().unwrap();
    settle(authority);
}

/// Revocation before acceptance, for each revoking transition: the earlier
/// resolution is stale, whatever the request presents; a fresh resolution
/// reflects the new authority.
#[test]
fn every_revoking_transition_before_acceptance_refuses_earlier_authority() {
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let fresh = |service: &mut AuthenticationService<'_>| {
        let issued = token(h.login(service, USERNAME, PASSWORD));
        let csrf = csrf_of(service, &issued);
        (authorized(service, &evidence(&issued, "", &csrf, for_write())), issued, csrf)
    };

    // Individual logout, of this session and of another one.
    let (earlier, issued, csrf) = fresh(&mut service);
    assert!(matches!(service.logout(&issued).unwrap(), Completion::LoggedOut(true)));
    assert_eq!(admits(&gate, earlier, for_write()), Err(Refused::Stale));
    assert_eq!(denied(&mut service, &evidence(&issued, "", &csrf, for_write())), Denied::Unauthenticated);
    let (earlier, _, _) = fresh(&mut service);
    let (_, other, _) = fresh(&mut service);
    assert!(matches!(service.logout(&other).unwrap(), Completion::LoggedOut(true)));
    assert_eq!(admits(&gate, earlier, for_write()), Err(Refused::Stale), "conservative: any revocation");

    // A logout that finds nothing changes nothing.
    let (earlier, _, _) = fresh(&mut service);
    assert!(matches!(service.logout("no-such-session").unwrap(), Completion::LoggedOut(false)));
    assert_eq!(admits(&gate, earlier, for_write()), Ok(Principal::Operator));

    // Global invalidation.
    let (earlier, issued, csrf) = fresh(&mut service);
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated));
    assert_eq!(admits(&gate, earlier, for_write()), Err(Refused::Stale));
    assert_eq!(denied(&mut service, &evidence(&issued, "", &csrf, for_write())), Denied::Unauthenticated);

    // Password change, initiated by the session it then revokes.
    let (earlier, issued, csrf) = fresh(&mut service);
    let initiating = session(&mut service, &issued);
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)));
    assert!(matches!(complete(&mut service, &change).unwrap(), Completion::PasswordChanged));
    drop(change);
    assert_eq!(admits(&gate, earlier, for_write()), Err(Refused::Stale));
    assert_eq!(denied(&mut service, &evidence(&issued, "", &csrf, for_write())), Denied::Unauthenticated);

    // Disablement: the operator's earlier authority is stale, and the mode
    // is now the visitor's.
    let issued = token(h.login(&mut service, USERNAME, NEW_PASSWORD));
    let csrf = csrf_of(&mut service, &issued);
    let earlier = authorized(&mut service, &evidence(&issued, "", &csrf, for_read()));
    let initiating = session(&mut service, &issued);
    let disable = accepted(service.begin_disable(&initiating, text(USERNAME), text(NEW_PASSWORD)));
    assert!(matches!(complete(&mut service, &disable).unwrap(), Completion::Disabled));
    drop(disable);
    assert_eq!(admits(&gate, earlier, for_read()), Err(Refused::Stale));
    let visitor = authorized(&mut service, &evidence(&issued, "", "", for_read()));
    assert_eq!(visitor.principal(), Principal::Visitor);

    // Enablement: the visitor's earlier authority is stale, and a visitor is
    // no longer admitted.
    let enable = accepted(service.begin_enable(text(USERNAME), text(PASSWORD), text(PASSWORD)));
    assert!(matches!(complete(&mut service, &enable).unwrap(), Completion::Enabled));
    drop(enable);
    assert_eq!(admits(&gate, visitor, for_read()), Err(Refused::Stale));
    assert_eq!(denied(&mut service, &evidence("", VISITOR, "", for_read())), Denied::Unauthenticated);
    service.close().unwrap();
    settle(authority);
}

/// Acceptance before revocation: a logout that arrives while an acceptance
/// holds the gate commits only after that acceptance is complete; the work
/// accepted stays accepted and nothing is admitted on the old authority
/// afterwards. Unrelated acceptance is not held up meanwhile.
#[test]
fn acceptance_under_way_completes_before_a_revocation_commits() {
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let csrf = csrf_of(&mut service, &issued);
    let first = authorized(&mut service, &evidence(&issued, "", &csrf, for_write()));
    let unrelated = authorized(&mut service, &evidence(&issued, "", "", for_read()));
    let later = authorized(&mut service, &evidence(&issued, "", &csrf, for_write()));

    let (admitted, accepted_rx) = mpsc::channel();
    let (finish, finish_rx) = mpsc::channel::<()>();
    let acceptor = {
        let gate = Arc::clone(&gate);
        thread::spawn(move || {
            let admitting = gate.admit(first, for_write()).expect("current at its acceptance");
            // Another acceptance, on another thread, proceeds while this one
            // holds the gate.
            let other = thread::scope(|scope| {
                scope.spawn(|| gate.admit(unrelated, for_read()).map(|admitted| admitted.principal())).join().unwrap()
            });
            admitted.send(other).unwrap();
            finish_rx.recv().unwrap();
            drop(admitting);
        })
    };
    assert_eq!(accepted_rx.recv_timeout(Duration::from_secs(10)).unwrap(), Ok(Principal::Operator));
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        finish.send(()).unwrap();
    });
    let started = std::time::Instant::now();
    assert!(matches!(service.logout(&issued).unwrap(), Completion::LoggedOut(true)));
    assert!(started.elapsed() >= Duration::from_millis(150), "the logout waited for the acceptance under way");
    acceptor.join().unwrap();
    releaser.join().unwrap();
    assert_eq!(admits(&gate, later, for_write()), Err(Refused::Stale));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn expiration_is_enforced_at_actual_acceptance() {
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::new(1).expect("one hour"));
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let lifetime = 3_600_000;
    let resolved = authorized(&mut service, &evidence(&issued, "", "", for_read()));
    h.at(T0 + lifetime - 1);
    let still = authorized(&mut service, &evidence(&issued, "", "", for_read()));
    assert_eq!(admits(&gate, still, for_read()), Ok(Principal::Operator));
    // Resolved while valid, accepted once expired: refused.
    h.at(T0 + lifetime);
    assert_eq!(admits(&gate, resolved, for_read()), Err(Refused::Expired));
    assert_eq!(denied(&mut service, &evidence(&issued, "", "", for_read())), Denied::Unauthenticated);
    service.close().unwrap();
    settle(authority);
}

/// A failed (rolled back) mutation leaves authority current; an uncertain
/// one fences admission and resolution until reconciliation establishes its
/// outcome, which then decides the authority.
#[test]
fn failed_and_uncertain_transitions_receive_accurate_disposition() {
    use super::super::super::tests::fault as storage_fault;
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let csrf = csrf_of(&mut service, &issued);

    // Rolled back: nothing changes; earlier authority stays admissible.
    let earlier = authorized(&mut service, &evidence(&issued, "", &csrf, for_write()));
    super::super::super::service_tests::fault::arm(super::super::super::service_tests::fault::Fault::BodyFails);
    assert!(service.logout(&issued).is_err());
    assert!(!gate.fenced());
    assert_eq!(admits(&gate, earlier, for_write()), Ok(Principal::Operator));

    // Uncertain: fenced; nothing is admitted or resolved until reconciled.
    let earlier = authorized(&mut service, &evidence(&issued, "", &csrf, for_write()));
    // The snapshot read commits first; the replacement is the next commit.
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(uncertain) = service.invalidate_sessions().unwrap() else { panic!("uncertain") };
    assert!(gate.fenced());
    assert_eq!(gate.current(), None);
    let revision_held = Authorization::new(u64::MAX, Principal::Operator, None, true, for_read(), None, None);
    assert_eq!(admits(&gate, revision_held, for_read()), Err(Refused::Stale));
    // Resolution reconciles first; the invalidation was applied.
    assert_eq!(denied(&mut service, &evidence(&issued, "", &csrf, for_write())), Denied::Unauthenticated);
    assert!(!gate.fenced());
    assert_eq!(admits(&gate, earlier, for_write()), Err(Refused::Stale));
    assert!(service.resolve(&uncertain).is_ok());
    service.close().unwrap();
    settle(authority);
}

fn parts<'a>(owner_key: &'a str, fingerprint: &'a str, display_name: &'a str) -> CreationParts<'a> {
    CreationParts {
        owner_key,
        operation_id: OPERATION,
        generation: GENERATION,
        operation_type: DISABLED_CATEGORY_CREATION,
        target_scope: SCOPE,
        admission_deadline: DEADLINE,
        capability: "deliver",
        fingerprint_version: 1,
        fingerprint,
        display_name,
        directory_slug: "drafts",
    }
}

fn creation(ticket: &str, display_name: &str) -> Option<Box<CreationEvidence>> {
    Some(Box::new(CreationEvidence {
        ticket: Zeroizing::new(ticket.to_owned()),
        operation_type: Zeroizing::new(DISABLED_CATEGORY_CREATION.to_owned()),
        target_scope: Zeroizing::new(SCOPE.to_owned()),
        display_name: Zeroizing::new(display_name.to_owned()),
        directory_slug: Zeroizing::new("drafts".to_owned()),
    }))
}

/// Keyed creation ownership is derived from the request's own principal and
/// the fingerprint from its own intent; a forged owner key or fingerprint,
/// another owner's ticket or another intent does not bind.
#[test]
fn a_keyed_creation_binds_only_its_verified_ticket_owner_and_fingerprint() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let csrf = csrf_of(&mut service, &issued);
    let keys = service.security().unwrap();
    let resolved = service.resolve_session(&issued).unwrap().unwrap();
    let owner = keys.creation_owner_key(CreationOwner::Operator(&resolved)).unwrap();
    let identity = TicketIdentity::new(GENERATION, OPERATION, DISABLED_CATEGORY_CREATION, SCOPE, DEADLINE).unwrap();
    let ticket = keys.creation_ticket(&owner, &identity, Capability::Deliver);
    let visitor_owner = keys.creation_owner_key(CreationOwner::Visitor(Visitor::new(VISITOR).unwrap())).unwrap();
    let foreign = keys.creation_ticket(&visitor_owner, &identity, Capability::Deliver);
    let fields = [
        ("displayName", security::IntentValue::Text("Drafts")),
        ("directorySlug", security::IntentValue::Text("drafts")),
        ("enabled", security::IntentValue::Boolean(false)),
    ];
    let fingerprint = keys.payload_fingerprint(DISABLED_CATEGORY_CREATION, &security::Intent::new(&fields).unwrap()).unwrap().hex();
    drop(keys);

    let mut request = evidence(&issued, "", &csrf, for_proceed());
    request.creation = creation(ticket.as_str(), "Drafts");
    let mut admitted = authorized(&mut service, &request);
    assert!(admitted.binds_creation());
    let binding: CreationBinding = admitted.creation.take().unwrap();
    let zero = "0".repeat(64);
    assert!(binding.binds(&parts(owner.as_str(), &fingerprint, "Drafts")));
    assert!(!binding.binds(&parts(visitor_owner.as_str(), &fingerprint, "Drafts")), "a forged owner key");
    assert!(!binding.binds(&parts(owner.as_str(), &zero, "Drafts")), "a forged fingerprint");
    assert!(!binding.binds(&parts(owner.as_str(), &fingerprint, "Drafts!")), "another intent");

    // Another owner's ticket is indistinguishable from a forgery; a reading
    // authority binds no creation; another operation type is refused.
    request.creation = creation(foreign.as_str(), "Drafts");
    assert_eq!(denied(&mut service, &request), Denied::Ticket(security::TicketRefusal::Invalid));
    let mut reading = evidence(&issued, "", "", for_read());
    reading.creation = creation(ticket.as_str(), "Drafts");
    assert_eq!(denied(&mut service, &reading), Denied::Creation);
    request.creation = creation(ticket.as_str(), "Drafts");
    request.creation.as_mut().unwrap().operation_type = Zeroizing::new("notes.page.create".to_owned());
    assert_eq!(denied(&mut service, &request), Denied::Creation);
    // F04: a creation is authorized only for the page that accepts it.
    let mut submitting = evidence(&issued, "", &csrf, for_write());
    submitting.creation = creation(ticket.as_str(), "Drafts");
    assert_eq!(denied(&mut service, &submitting), Denied::Creation);
    service.close().unwrap();
    settle(authority);
}

/// The authorization's working reservations are returned once it is
/// resolved (the derived keys and the fingerprint workspace with it).
#[test]
fn authorization_returns_its_working_reservations() {
    let h = Harness::new(false);
    let authority = h.authority();
    let ledger = Arc::clone(authority.ledger());
    let mut service = h.service(&authority, Settings::default());
    let before = ledger.in_use(Resource::Authentication);
    let visitor_csrf = service.security().unwrap().visitor_csrf_token(Visitor::new(VISITOR).unwrap()).as_str().to_owned();
    for _ in 0..3 {
        let _ = authorized(&mut service, &evidence("", VISITOR, &visitor_csrf, for_write()));
    }
    assert_eq!(ledger.in_use(Resource::Authentication), before);
    service.close().unwrap();
    settle(authority);
}

/// Every ordinary Authentication unit the ledger still has, held: whatever
/// then needs another unit is refused.
fn saturate(ledger: &Arc<crate::jobs::resources::Ledger>) -> Vec<Reservation> {
    let mut held = Vec::new();
    while let Ok(unit) = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 0))]) {
        held.push(unit);
    }
    held
}

/// F02: one admitted authorization is one Authentication unit, from its
/// admission to its release. With every other unit held, an enabled keyed
/// authorization (mode read, keys, session resolution, CSRF, ticket,
/// fingerprint workspace, binding) and a disabled one still resolve under
/// the admitted unit alone; the answer keeps that unit and the admitted bytes
/// (evidence, holders, boxed result) for its retention, and only the working
/// bytes are returned. A denial keeps them alike.
#[test]
fn one_admitted_unit_covers_the_whole_authorization_and_its_retained_result() {
    for enabled in [true, false] {
        let h = Harness::new(enabled);
        let authority = h.authority();
        let ledger = Arc::clone(authority.ledger());
        let mut service = h.service(&authority, Settings::default());
        let (session, csrf, keys_csrf) = if enabled {
            let issued = token(h.login(&mut service, USERNAME, PASSWORD));
            let csrf = csrf_of(&mut service, &issued);
            (issued, csrf, String::new())
        } else {
            let visitor_csrf = service.security().unwrap().visitor_csrf_token(Visitor::new(VISITOR).unwrap()).as_str().to_owned();
            (String::new(), String::new(), visitor_csrf)
        };
        let keys = service.security().unwrap();
        let owner = if enabled {
            let resolved = service.resolve_session(&session).unwrap().unwrap();
            keys.creation_owner_key(CreationOwner::Operator(&resolved)).unwrap()
        } else {
            keys.creation_owner_key(CreationOwner::Visitor(Visitor::new(VISITOR).unwrap())).unwrap()
        };
        let identity = TicketIdentity::new(GENERATION, OPERATION, DISABLED_CATEGORY_CREATION, SCOPE, DEADLINE).unwrap();
        let ticket = keys.creation_ticket(&owner, &identity, Capability::Deliver);
        drop(keys);
        let (visitor, submitted) = if enabled { ("", csrf.as_str()) } else { (VISITOR, keys_csrf.as_str()) };
        let mut request = evidence(&session, visitor, submitted, for_proceed());
        request.creation = creation(ticket.as_str(), "Drafts");
        let admitted_bytes = 1 << 20;
        let before = ledger.in_use(Resource::Authentication);
        let input = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, admitted_bytes))]).unwrap();
        let held = saturate(&ledger);
        service.admit_input(input);
        let authorization = service.authorize(&request).expect("served under the admitted unit alone").expect("authorized");
        assert!(authorization.binds_creation(), "enabled {enabled}");
        let retained = service.take_input().expect("the answer keeps its reservation");
        assert_eq!(retained.holds(Resource::Authentication), Need::new(1, admitted_bytes), "one unit and the admitted bytes");
        assert_eq!(ledger.in_use(Resource::Authentication).count, before.count + 1 + held.len(), "no other unit is held");
        // A denial is retained alike.
        let input = retained;
        service.admit_input(input);
        let mut wrong = evidence(&session, visitor, &"0".repeat(64), for_proceed());
        wrong.creation = creation(ticket.as_str(), "Drafts");
        assert_eq!(service.authorize(&wrong).unwrap().unwrap_err(), Denied::Csrf);
        let retained = service.take_input().expect("a denial keeps its reservation");
        assert_eq!(retained.holds(Resource::Authentication), Need::new(1, admitted_bytes));
        drop((retained, held));
        assert_eq!(ledger.in_use(Resource::Authentication), before, "the release returns everything");
        service.close().unwrap();
        settle(authority);
    }
}


/// An issuance of `action` naming the Tag catalogue (NAA-WP5-C-C2).
fn for_issuance(action: Action) -> Binding {
    let recovery = matches!(action, Action::CreationRecover | Action::CreationResume);
    let target = Target::Creation { submission: Some(1), operation_type: "settings.tag.create", scope: "tags", exclusive: false, operation: recovery.then_some(OPERATION) };
    Binding::of(action, &target)
}

#[test]
fn an_issuance_authorization_carries_the_owner_its_own_evidence_derives() {
    let h = Harness::new(true);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let csrf = csrf_of(&mut service, &issued);
    let resolved = service.resolve_session(&issued).unwrap().expect("a valid session");
    let operator = service.security().unwrap().creation_owner_key(CreationOwner::Operator(&resolved)).unwrap().issuance();
    let owner_of = |gate: &Gate, authorization: Authorization, presented: Binding| gate.admit(authorization, presented).map(|mut admitted| match admitted.take_owner() {
        Some(super::Owner::Creation(owner)) => Some(owner),
        _ => None,
    });
    // Every original issuance and every recovery issuance needs the
    // request's own verified CSRF; only the read-only resume needs none.
    let wrong = "0".repeat(csrf.len());
    for action in [Action::CreationIssue, Action::CreationPrepare, Action::CreationRecover] {
        assert_eq!(denied(&mut service, &evidence(&issued, "", "", for_issuance(action))), Denied::Csrf, "{action:?}");
        assert_eq!(denied(&mut service, &evidence(&issued, "", &wrong, for_issuance(action))), Denied::Csrf, "{action:?}");
        let authorization = authorized(&mut service, &evidence(&issued, "", &csrf, for_issuance(action)));
        assert_eq!(owner_of(&gate, authorization, for_issuance(action)), Ok(Some(operator)));
    }
    let authorization = authorized(&mut service, &evidence(&issued, "", "", for_issuance(Action::CreationResume)));
    assert_eq!(owner_of(&gate, authorization, for_issuance(Action::CreationResume)), Ok(Some(operator)));
    // An authorization resolved without CSRF is never admitted for an
    // original issuance, whichever issuing action it names.
    let resuming = authorized(&mut service, &evidence(&issued, "", "", for_issuance(Action::CreationResume)));
    assert_eq!(owner_of(&gate, resuming, for_issuance(Action::CreationPrepare)), Err(Refused::Mismatch));
    // An issuance authorization admits nothing else, and nothing else issues.
    let issuing = authorized(&mut service, &evidence(&issued, "", &csrf, for_issuance(Action::CreationIssue)));
    assert_eq!(owner_of(&gate, issuing, for_write()), Err(Refused::Mismatch));
    let writing = authorized(&mut service, &evidence(&issued, "", &csrf, for_write()));
    assert_eq!(owner_of(&gate, writing, for_issuance(Action::CreationIssue)), Err(Refused::Mismatch));
    let preparing = authorized(&mut service, &evidence(&issued, "", &csrf, for_issuance(Action::CreationPrepare)));
    assert_eq!(owner_of(&gate, preparing, for_issuance(Action::CreationIssue)), Err(Refused::Mismatch));
    // Without a session nothing is issued.
    assert_eq!(denied(&mut service, &evidence("", VISITOR, "", for_issuance(Action::CreationPrepare))), Denied::Unauthenticated);
    service.close().unwrap();
    settle(authority);

    // Disabled: the visitor's owner, never another's; no visitor, no owner.
    let h = Harness::new(false);
    let authority = h.authority();
    let gate = Arc::clone(authority.gate());
    let mut service = h.service(&authority, Settings::default());
    let keys = service.security().unwrap();
    let visitor = keys.creation_owner_key(CreationOwner::Visitor(Visitor::new(VISITOR).unwrap())).unwrap().issuance();
    let visitor_csrf = keys.visitor_csrf_token(Visitor::new(VISITOR).unwrap()).as_str().to_owned();
    drop(keys);
    let wrong = "0".repeat(visitor_csrf.len());
    for action in [Action::CreationIssue, Action::CreationPrepare, Action::CreationRecover] {
        assert_eq!(denied(&mut service, &evidence("", VISITOR, "", for_issuance(action))), Denied::Csrf, "{action:?}");
        assert_eq!(denied(&mut service, &evidence("", VISITOR, &wrong, for_issuance(action))), Denied::Csrf, "{action:?}");
        let authorization = authorized(&mut service, &evidence("", VISITOR, &visitor_csrf, for_issuance(action)));
        assert_eq!(owner_of(&gate, authorization, for_issuance(action)), Ok(Some(visitor)));
    }
    let authorization = authorized(&mut service, &evidence("", VISITOR, "", for_issuance(Action::CreationResume)));
    assert_eq!(owner_of(&gate, authorization, for_issuance(Action::CreationResume)), Ok(Some(visitor)));
    assert_ne!(visitor, operator);
    assert_eq!(denied(&mut service, &evidence("", "", "", for_issuance(Action::CreationPrepare))), Denied::Csrf);
    assert_eq!(denied(&mut service, &evidence("", "", "", for_issuance(Action::CreationResume))), Denied::Owner);
    service.close().unwrap();
    settle(authority);
}
