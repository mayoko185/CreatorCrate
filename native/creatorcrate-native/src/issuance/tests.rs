//! The issuance request's validation before acceptance, and the retained
//! ticket's clearing representation.

use super::*;
use crate::authentication::security::{Capability, CreationOwner, Security, TicketIdentity};

fn owner() -> IssuanceOwner {
    crate::authentication::security::tests_issuance_owner()
}

#[test]
fn requests_are_validated_before_acceptance() {
    let owner = owner();
    let refused = |kind, operation_type, scope, operation| Request::new(kind, &owner, operation_type, scope, false, operation).unwrap_err().0;
    assert_eq!(refused("creation_issue", "notes.unknown.create", "books", None), "unsupported_type");
    assert_eq!(refused("creation_issue", "notes.book.create", "book", None), "invalid_scope");
    assert_eq!(refused("creation_recover", "notes.book.create", "books", None), "input_invalid");
    assert_eq!(refused("creation_resume", "notes.book.create", "books", Some("ABCDEF0123456789abcdef0123456789")), "input_invalid");
    let Ok(Request::Issue(first)) = Request::new("creation_prepare", &owner, "notes.page.create", "book:3", false, None) else { panic!() };
    let Ok(Request::Issue(second)) = Request::new("creation_issue", &owner, "settings.tag.create", "tags", true, None) else { panic!() };
    assert!(first.exclusive, "a type with exclusive issuance is always exclusive");
    assert!(second.exclusive, "exclusive as asked");
    assert_ne!(first.operation_id, second.operation_id);
    assert_eq!(first.operation_id.len(), 32);
    assert_eq!(first.owner_key, owner.hex());
    assert_eq!(first.admission_deadline - first.issued_at, ADMISSION_WINDOW_MS);
    let Ok(Request::Recover { recovery, resume: true }) =
        Request::new("creation_resume", &owner, "notes.page.create", "chapter:5", false, Some(&"ab".repeat(16)))
    else {
        panic!()
    };
    assert_eq!(recovery.operation_id, "ab".repeat(16));
}

/// The signed ticket moves into the retained outcome as a clearing
/// representation, byte for byte; it is reported exactly, the reply tree's
/// copy is cleared once encoded, and no diagnostic shows it.
#[test]
fn the_retained_ticket_is_moved_exactly_into_clearing_storage() {
    let keys = Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let session = crate::authentication::service::ResolvedSession::fixture("operator", "unused");
    let owner = keys.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let (generation, operation) = ("a".repeat(32), "b".repeat(32));
    let identity = TicketIdentity::new(&generation, &operation, "settings.tag.create", "tags", 1_700_000_000_000).unwrap();
    for capability in [Capability::Deliver, Capability::Verify] {
        let ticket = keys.creation_ticket(&owner, &identity, capability);
        let exact = ticket.as_str().to_owned();
        let text: Zeroizing<String> = ticket.into_text();
        assert_eq!(text.as_str(), exact, "moved, unchanged");
        let mut outcome = Outcome::new("issue", "settings.tag.create");
        outcome.disposition = "issued";
        outcome.ticket = Some(text);
        assert!(!format!("{outcome:?}").contains(&exact), "no diagnostic shows it");
        let retained = Retained(Arc::new(outcome));
        let mut reply = json!({ "type": "job", "result": summary(&retained).unwrap() });
        assert_eq!(reply["result"][KIND]["ticket"].as_str(), Some(exact.as_str()), "reported exactly");
        clear_summary(&mut reply);
        assert_eq!(reply["result"][KIND]["ticket"].as_str(), Some(""), "the tree's copy is cleared");
        // The retained outcome's own storage is cleared as it is dropped.
        let Some(outcome) = retained.0.downcast_ref::<Outcome>() else { panic!() };
        assert_eq!(outcome.ticket.as_deref().map(String::as_str), Some(exact.as_str()));
    }
}
