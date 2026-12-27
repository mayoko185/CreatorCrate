use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use super::*;

fn clock_at(now: &Arc<AtomicI64>) -> Clock {
    let now = Arc::clone(now);
    Arc::new(move || now.load(Ordering::SeqCst))
}

fn gate() -> (Gate, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(1_000));
    (Gate::new(clock_at(&now)), now)
}

/// The binding the helpers' authorizations are for: new work.
fn write() -> Binding {
    Binding::of(Action::JobSubmit, &Target::Submission { submission: 1, kind: Some("k"), project: Some("p") })
}

fn read() -> Binding {
    Binding::of(Action::JobQuery, &Target::Job(1))
}

fn resolved(gate: &Gate, csrf: bool) -> Authorization {
    Authorization::new(gate.current().expect("unfenced"), Principal::Operator, Some(2_000), csrf, write(), None, None)
}

#[test]
fn current_authority_is_admitted() {
    let (gate, _) = gate();
    let admitted = gate.admit(resolved(&gate, true), write()).expect("current");
    assert_eq!(admitted.principal(), Principal::Operator);
}

#[test]
fn a_transition_before_acceptance_makes_every_earlier_resolution_stale() {
    let (gate, _) = gate();
    let earlier = resolved(&gate, true);
    gate.transition().applied();
    assert_eq!(gate.admit(earlier, write()).unwrap_err(), Refused::Stale);
    // Resolved again, after the transition: current.
    assert!(gate.admit(resolved(&gate, true), write()).is_ok());
}

#[test]
fn a_refused_or_rolled_back_transition_changes_nothing() {
    let (gate, _) = gate();
    let before = gate.current();
    let earlier = resolved(&gate, true);
    drop(gate.transition());
    assert_eq!(gate.current(), before);
    assert!(gate.admit(earlier, write()).is_ok());
}

#[test]
fn an_uncertain_transition_fences_until_reconciled() {
    let (gate, _) = gate();
    let earlier = resolved(&gate, true);
    gate.transition().uncertain();
    assert!(gate.fenced());
    assert_eq!(gate.current(), None, "nothing is resolved while fenced");
    assert_eq!(gate.admit(earlier, write()).unwrap_err(), Refused::Stale);
    let during = Authorization::new(1, Principal::Operator, None, true, write(), None, None);
    assert_eq!(gate.admit(during, write()).unwrap_err(), Refused::Stale, "not even the fenced revision");
    gate.reconciled();
    assert!(!gate.fenced());
    assert_eq!(gate.current(), Some(2), "reconciliation advances the revision again");
    let stale = Authorization::new(1, Principal::Operator, None, true, write(), None, None);
    assert_eq!(gate.admit(stale, write()).unwrap_err(), Refused::Stale);
    assert!(gate.admit(resolved(&gate, true), write()).is_ok());
    // Reconciling an unfenced gate changes nothing.
    gate.reconciled();
    assert_eq!(gate.current(), Some(2));
}

#[test]
fn expiration_is_enforced_at_acceptance() {
    let (gate, now) = gate();
    let authorization = resolved(&gate, true);
    now.store(2_000, Ordering::SeqCst);
    assert_eq!(gate.admit(authorization, write()).unwrap_err(), Refused::Expired);
    now.store(1_999, Ordering::SeqCst);
    assert!(gate.admit(resolved(&gate, true), write()).is_ok());
    // A disabled-mode visitor has no session to expire.
    now.store(i64::MAX, Ordering::SeqCst);
    let visitor = Authorization::new(gate.current().unwrap(), Principal::Visitor, None, true, write(), None, None);
    assert_eq!(gate.admit(visitor, write()).unwrap().principal(), Principal::Visitor);
}

#[test]
fn a_state_change_needs_verified_csrf() {
    let (gate, _) = gate();
    assert_eq!(gate.admit(resolved(&gate, false), write()).unwrap_err(), Refused::Csrf);
    let reading = Authorization::new(gate.current().unwrap(), Principal::Operator, Some(2_000), false, read(), None, None);
    assert!(gate.admit(reading, read()).is_ok());
}

/// F04: an authorization admits only the action and target it was resolved
/// for, whatever purpose another request shares with it.
#[test]
fn an_authorization_admits_only_its_own_action_and_target() {
    let (gate, _) = gate();
    let current = |binding: Binding| Authorization::new(gate.current().unwrap(), Principal::Operator, Some(2_000), true, binding, None, None);
    // Another action of the same purpose.
    let cancel = Binding::of(Action::JobCancel, &Target::Job(1));
    assert_eq!(gate.admit(current(write()), cancel).unwrap_err(), Refused::Mismatch);
    assert_eq!(gate.admit(current(cancel), Binding::of(Action::JobProceed, &Target::Job(1))).unwrap_err(), Refused::Mismatch);
    // Another target of the same action.
    assert_eq!(gate.admit(current(cancel), Binding::of(Action::JobCancel, &Target::Job(2))).unwrap_err(), Refused::Mismatch);
    let other = Binding::of(Action::JobSubmit, &Target::Submission { submission: 1, kind: Some("k"), project: Some("q") });
    assert_eq!(gate.admit(current(write()), other).unwrap_err(), Refused::Mismatch, "another project");
    let result = |session| Binding::of(Action::ReportRead, &Target::Result { job: 1, session });
    assert_eq!(gate.admit(current(result(5)), result(6)).unwrap_err(), Refused::Mismatch, "another result");
    // Reading authority used for a state change.
    assert_eq!(gate.admit(current(read()), write()).unwrap_err(), Refused::Mismatch);
    // Its own action and target.
    assert!(gate.admit(current(cancel), cancel).is_ok());
    assert!(gate.admit(current(result(5)), result(5)).is_ok());
}

/// F04: a creation binding is admitted only for the authorizing
/// `job_proceed` page, never for new work, cancellation or reads.
#[test]
fn a_creation_binding_is_admitted_only_for_its_proceed_page() {
    let (gate, _) = gate();
    let owner = "1".repeat(64);
    let creation = Some(CreationBinding::of(&parts(&owner, "Drafts")));
    let bound = |binding: Binding| Authorization::new(gate.current().unwrap(), Principal::Visitor, None, true, binding, creation, None);
    for binding in [write(), Binding::of(Action::JobCancel, &Target::Job(1)), read()] {
        assert_eq!(gate.admit(bound(binding), binding).unwrap_err(), Refused::Mismatch, "{binding:?}");
    }
    let proceed = Binding::of(Action::JobProceed, &Target::Job(1));
    let mut admitted = gate.admit(bound(proceed), proceed).unwrap();
    assert!(admitted.take_creation().is_some());
}

#[test]
fn actions_are_a_closed_set_with_fixed_purposes() {
    for (action, name) in ACTIONS {
        assert_eq!(Action::parse(name), Some(action));
        assert_eq!(action.name(), name);
    }
    assert_eq!(Action::parse("job_release"), None, "settlement is no authorized action");
    assert_eq!(Action::parse("authorize"), None);
    let writes: Vec<_> = ACTIONS.iter().filter(|(action, _)| action.purpose() == Purpose::Write).map(|(_, name)| *name).collect();
    assert_eq!(
        writes,
        [
            "job_submit",
            "job_cancel",
            "job_proceed",
            "report_release",
            "creation_issue",
            "creation_prepare",
            "creation_recover",
            "creation_close"
        ]
    );
    // Every original issuance is a state change with its own CSRF; only the
    // read-only resume of an accepted operation needs none.
    let issuing: Vec<_> = ACTIONS.iter().filter(|(action, _)| action.owned_creation().is_some()).map(|(_, name)| *name).collect();
    assert_eq!(
        issuing,
        [
            "creation_issue",
            "creation_prepare",
            "creation_recover",
            "creation_resume",
            "creation_status",
            "creation_list",
            "creation_close"
        ]
    );
    assert_eq!(Action::CreationPrepare.purpose(), Purpose::Write);
    assert_eq!(Action::CreationResume.purpose(), Purpose::Read);
    // The managed Backup listing and validation only read; creating or
    // deleting a Backup is a CSRF-protected job.
    assert_eq!(Action::BackupList.purpose(), Purpose::Read);
    assert_eq!(Action::BackupInspect.purpose(), Purpose::Read);
}

/// Acceptance before revocation: the transition waits for the acceptance
/// already under way and only then commits; the accepted work stands.
#[test]
fn acceptance_under_way_is_ordered_before_a_transition() {
    let (gate, _) = gate();
    let gate = Arc::new(gate);
    let admitted = gate.admit(resolved(&gate, true), write()).unwrap();
    // Read before the transition waits: a second shared hold on this thread
    // while a writer waits would wait behind that writer.
    let accepted_at = admitted.authorization.revision;
    let (committed, observed) = mpsc::channel();
    let transition = {
        let gate = Arc::clone(&gate);
        thread::spawn(move || {
            let held = gate.transition();
            committed.send(()).unwrap();
            held.applied();
        })
    };
    // The transition cannot take the gate while the acceptance holds it.
    assert!(observed.recv_timeout(Duration::from_millis(200)).is_err());
    drop(admitted);
    observed.recv_timeout(Duration::from_secs(10)).expect("the transition proceeds once the acceptance is complete");
    transition.join().unwrap();
    assert_eq!(gate.current(), Some(accepted_at + 1));
}

/// Acceptances share the gate: one in progress never holds up another.
#[test]
fn acceptances_proceed_together() {
    let (gate, _) = gate();
    let gate = Arc::new(gate);
    let barrier = Arc::new(Barrier::new(2));
    let first = gate.admit(resolved(&gate, true), write()).unwrap();
    let other = {
        let (gate, barrier) = (Arc::clone(&gate), Arc::clone(&barrier));
        thread::spawn(move || {
            let authorization = resolved(&gate, true);
            let admitted = gate.admit(authorization, write()).is_ok();
            barrier.wait();
            admitted
        })
    };
    // Rendezvous while the first acceptance still holds the gate.
    barrier.wait();
    assert!(other.join().unwrap());
    drop(first);
}

fn parts<'a>(owner_key: &'a str, display_name: &'a str) -> CreationParts<'a> {
    CreationParts {
        owner_key,
        operation_id: "0123456789abcdef0123456789abcdef",
        generation: "fedcba9876543210fedcba9876543210",
        operation_type: "projects.asset-category.disabled.create",
        target_scope: "project:7:asset-categories",
        admission_deadline: 1_900_000_000_000,
        capability: "deliver",
        fingerprint_version: 1,
        fingerprint: "ab",
        display_name,
        directory_slug: "drafts",
    }
}

#[test]
fn a_creation_binding_binds_every_part() {
    let owner = "1".repeat(64);
    let bound = CreationBinding::of(&parts(&owner, "Drafts"));
    assert!(bound.binds(&parts(&owner, "Drafts")));
    let other = "2".repeat(64);
    assert!(!bound.binds(&parts(&other, "Drafts")), "another owner");
    assert!(!bound.binds(&parts(&owner, "Drafts ")), "another intent");
    let mut changed = parts(&owner, "Drafts");
    changed.capability = "verify";
    assert!(!bound.binds(&changed));
    let mut changed = parts(&owner, "Drafts");
    changed.fingerprint = "ac";
    assert!(!bound.binds(&changed));
    // Length prefixes keep adjacent parts apart.
    let mut shifted = parts(&owner, "Draftsd");
    shifted.directory_slug = "rafts";
    assert!(!bound.binds(&shifted));
}

#[test]
fn an_authorization_is_fixed_size() {
    assert!(std::mem::size_of::<Authorization>() <= 128, "{}", std::mem::size_of::<Authorization>());
    assert_eq!(std::mem::size_of::<Action>(), 1);
    assert_eq!(ACTIONS.len(), 35);
}

mod service;
