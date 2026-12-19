//! The operator's exclusive offline conversion (NAA-R11-02-DEP-04 Option A,
//! `authentication::handoff`): the explicit confirmation contract, the
//! supplementary holder refusal, the accounted legacy examination and the
//! installation-specific conversion allocation (NAA-R11-02-DEP-02), a fresh
//! conversion preserving the historical authority, the repetition of an
//! attempt interrupted before its exchange, roll-forward only after it, and
//! the refusal of reconversion, historical reimport and every standing the
//! command does not convert. The operator's confirmation itself is an
//! approved precondition that nothing here verifies.

use std::ffi::OsStr;

use super::*;
use crate::authentication::conversion::Disposition;
use crate::authentication::handoff::{self, Affirmation, CONFIRMATIONS, Completed, EXCLUSIVE_ACCESS, HandoffError, OUTGOING_TERMINATED, RESTART_PREVENTED};

fn affirmed() -> Affirmation {
    Affirmation::confirmed(CONFIRMATIONS.map(OsStr::new)).expect("all three confirmations")
}

impl Fixture {
    /// One offline conversion command over this installation, under its own
    /// ownership.
    fn convert_offline(&self) -> Result<Completed, HandoffError> {
        let installation = self.establish();
        handoff::convert(&installation, affirmed(), &self.database, NOW)
    }
}

#[test]
fn the_handoff_needs_each_confirmation_exactly_once() {
    let confirmed = |words: &[&str]| Affirmation::confirmed(words.iter().map(OsStr::new)).is_some();
    assert!(confirmed(&[OUTGOING_TERMINATED, RESTART_PREVENTED, EXCLUSIVE_ACCESS]));
    assert!(confirmed(&[EXCLUSIVE_ACCESS, OUTGOING_TERMINATED, RESTART_PREVENTED]), "in any order");
    assert!(!confirmed(&[]));
    assert!(!confirmed(&[OUTGOING_TERMINATED, RESTART_PREVENTED]), "a missing confirmation");
    assert!(!confirmed(&[OUTGOING_TERMINATED, OUTGOING_TERMINATED, RESTART_PREVENTED, EXCLUSIVE_ACCESS]), "a repeated confirmation");
    assert!(!confirmed(&[OUTGOING_TERMINATED, RESTART_PREVENTED, "--yes"]), "anything else");
    assert!(!confirmed(&[OUTGOING_TERMINATED, RESTART_PREVENTED, EXCLUSIVE_ACCESS, "--force"]));
}

#[test]
fn a_fresh_conversion_is_examined_within_its_own_allocation_and_preserves_the_authority() {
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    assert_eq!(fx.standing(), Standing::Unconverted);

    let completed = fx.convert_offline().unwrap();
    let exclusive = &completed.exclusive;
    assert_eq!(exclusive.disposition, Disposition::Converted);
    assert_eq!(exclusive.converted.sessions, counts_of_historical());
    assert_converted(&fx, &exclusive.converted, &password_hash, &before, &originals);

    // The bounded pre-examination was held first in the allocation of the
    // authority the sized files bound, with no installed computation; the
    // examination then in that allocation with the installed credential's
    // term it established, then in the converted authority's own approved
    // allocation (computed here independently), the conversion's ledger.
    let accounting = exclusive.accounting.expect("a fresh conversion is examined");
    let (e, k) = (originals[0].1.1, originals[1].1.1);
    let bound = authority_bound(k).unwrap();
    let sizing = Sizing { enablement: e, credential: k, authority_bound: bound, reserved: reservation_bytes(e, k, bound).unwrap() };
    assert_eq!(exclusive.converted.sizing, sizing);
    let known = InstallationFacts { sizes: Sizes { authority: bound, ..Sizes::default() }, installed: 0 };
    assert_eq!(accounting.sizing, Allocation::calculate(known, 1).unwrap());
    assert_eq!(accounting.scan, super::super::scan_bytes(e, k).unwrap());
    assert!(accounting.scan <= sizing.reserved);
    let installed = InstallationFacts::examined(Sizes::default(), Credential::Stored(&password_hash)).installed;
    assert!(installed > 0);
    assert_eq!(accounting.installed, Some(installed), "established by the pre-examination");
    assert_eq!(accounting.examination, Allocation::calculate(InstallationFacts { installed, ..known }, 1).unwrap());
    let (_, own) = approved(true, &password_hash, 1);
    assert_eq!(accounting.conversion, own, "the installation-specific conversion allocation");
    assert_eq!(accounting.examination.computations, own.computations, "the examination already carries the installed term");
    assert!(sizing.reserved <= accounting.sizing.computations.total.bytes);
    assert!(accounting.sizing.computations.total.bytes <= accounting.conversion.computations.total.bytes);

    // Verified as ordinary startup admits it.
    let installation = fx.establish();
    let facts = crate::authentication::allocation::examine(&installation).unwrap();
    drop(installation);
    assert_eq!(completed.established, Allocation::calculate(facts, 1).unwrap());
    eprintln!(
        "EXCLUSIVE sizing={sizing:?} scan={} installed={:?} sizing_allocation={:?} examination_allocation={:?} conversion_allocation={:?} established={:?} computations sizing={} examination={} conversion={}",
        accounting.scan,
        accounting.installed,
        accounting.sizing.total_bytes(),
        accounting.examination.total_bytes(),
        accounting.conversion.total_bytes(),
        completed.established.total_bytes(),
        accounting.sizing.computations.total.bytes,
        accounting.examination.computations.total.bytes,
        accounting.conversion.computations.total.bytes,
    );
}

#[test]
fn a_disabled_installation_converts_offline_without_sessions() {
    let fx = Fixture::disabled(true);
    let before = fx.application_rows();
    let completed = fx.convert_offline().unwrap();
    let converted = &completed.exclusive.converted;
    assert_eq!(completed.exclusive.disposition, Disposition::Converted);
    assert!(!converted.enabled);
    assert_eq!(converted.sessions.imported, 0);
    let accounting = completed.exclusive.accounting.unwrap();
    assert_eq!(accounting.conversion, approved(false, "", 1).1);
    assert_eq!(accounting.installed, Some(0), "a disabled authority verifies nothing");
    assert_eq!(accounting.examination.computations, accounting.sizing.computations);
    assert_eq!(fx.standing(), Standing::Established { installation: converted.installation, store: converted.store });
    assert_eq!(fx.application_rows(), before, "application database unchanged");
}

#[test]
fn an_active_database_holder_is_refused_before_anything_changes() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let mut holder = child("hold", &fx.database);
    await_line(&mut holder, "ready");
    let before = snapshot(&fx.root);
    match fx.convert_offline() {
        Err(HandoffError::Holder(ConversionError::ForeignHolder { pid, .. })) => assert_eq!(pid, holder.id() as i32),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("converted while the application database was held"),
    }
    assert_eq!(snapshot(&fx.root), before, "nothing changed while held");
    assert_eq!(fx.standing(), Standing::Unconverted);
    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
    fx.convert_offline().unwrap();
}

#[test]
fn an_interruption_before_the_exchange_is_repeated_as_the_same_attempt() {
    for stop in [Stop::AfterIntent, Stop::DuringPreparation, Stop::DuringImport, Stop::AfterValidation, Stop::BeforeRetirement] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let before = fx.application_rows();
        let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
        stop::arm(stop);
        match fx.convert_offline() {
            Err(HandoffError::Conversion(ConversionError::Interrupted(at))) => assert_eq!(at, stop),
            other => panic!("{stop:?}: {:?}", other.err()),
        }
        let attempt = assert_interrupted(&fx, stop, &originals[0].1).expect("preparing evidence");
        let completed = fx.convert_offline().unwrap();
        assert_eq!(completed.exclusive.disposition, Disposition::Repeated, "{stop:?}");
        assert!(completed.exclusive.accounting.is_some(), "{stop:?}: examined and accounted again");
        let converted = &completed.exclusive.converted;
        assert_eq!((converted.installation, converted.store), attempt, "{stop:?}: the exact attempt completes");
        assert_converted(&fx, converted, &password_hash, &before, &originals);
    }
}

#[test]
fn after_the_exchange_the_command_only_rolls_forward() {
    for stop in [Stop::AfterExchange, Stop::AfterCredential] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let before = fx.application_rows();
        let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
        stop::arm(stop);
        assert!(matches!(fx.convert_offline(), Err(HandoffError::Conversion(ConversionError::Interrupted(_)))), "{stop:?}");
        let attempt = assert_interrupted(&fx, stop, &originals[0].1).expect("preparing evidence");
        let completed = fx.convert_offline().unwrap();
        assert_eq!(completed.exclusive.disposition, Disposition::RolledForward, "{stop:?}");
        assert_eq!(completed.exclusive.accounting, None, "{stop:?}: nothing re-examined");
        let converted = &completed.exclusive.converted;
        assert_eq!((converted.installation, converted.store), attempt);
        assert_converted(&fx, converted, &password_hash, &before, &originals);
    }
}

#[test]
fn reconversion_and_historical_reimport_are_refused_for_good() {
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    // Interrupted after activation: established, never converted again.
    stop::arm(Stop::AfterActivation);
    assert!(fx.convert_offline().is_err());
    let established = fx.standing();
    assert!(matches!(established, Standing::Established { .. }));
    let refused = |fx: &Fixture| match fx.convert_offline() {
        Err(error @ HandoffError::Standing(Standing::Established { .. })) => error.to_string(),
        other => panic!("{:?}", other.err()),
    };
    let before = snapshot(&fx.root);
    assert!(refused(&fx).contains("reconversion and historical reimport are refused"));
    assert_eq!(snapshot(&fx.root), before);
    // Reappearing outgoing material is never reimported.
    write_private(&fx.root.join(CREDENTIAL), credential_record(&hash("another password")).as_bytes());
    let before = snapshot(&fx.root);
    refused(&fx);
    assert_eq!(snapshot(&fx.root), before, "nothing imported, retired or replaced");
    assert_eq!(fx.standing(), established);
}

#[test]
fn standings_it_does_not_convert_are_refused_unchanged() {
    let empty = Fixture::new();
    let before = snapshot(&empty.root);
    match empty.convert_offline() {
        Err(error @ HandoffError::Standing(Standing::Absent)) => assert!(error.to_string().contains("--initialize-installation")),
        other => panic!("{:?}", other.err()),
    }
    assert_eq!(snapshot(&empty.root), before, "absence never authorizes anything");

    let fx = Fixture::enabled(&hash(PASSWORD));
    write_private(&fx.root.join(ENABLEMENT), b"not json");
    let before = snapshot(&fx.root);
    assert!(matches!(fx.convert_offline(), Err(HandoffError::Standing(Standing::Ambiguous(_)))));
    assert_eq!(snapshot(&fx.root), before, "ambiguous authority is never repaired");
}

#[test]
fn a_demonstrated_shortfall_is_reported_before_intent() {
    // Limitation A: the legitimate but very large historical credential of
    // `historical_resource_incompatibility_is_reported_before_intent`, whose
    // conversion reservation exceeds the installation's own approved
    // allocation. The bounded pre-examination establishes its installed
    // computation term, so the examination stops with the concrete
    // requirement against that allocation (never the initial one) before
    // either file is materialized, and nothing changes.
    let salt = secrets::base64url(&vec![3u8; 3 * 1024 * 1024]).replace('-', "+").replace('_', "/");
    let password_hash = format!("scrypt$16384$8$1${salt}$ZGVyaXZlZGtleWRlcml2ZWRrZXk=");
    let fx = Fixture::enabled(&password_hash);
    let before = snapshot(&fx.root);
    let standing = fx.standing();
    let k = fs::metadata(fx.root.join(CREDENTIAL)).unwrap().len();
    let e = fs::metadata(fx.root.join(ENABLEMENT)).unwrap().len();
    let bound = authority_bound(k).unwrap();
    let known = InstallationFacts { sizes: Sizes { authority: bound, ..Sizes::default() }, installed: 0 };
    let initial = Allocation::calculate(known, 1).unwrap().computations.total.bytes;
    let (_, own) = approved(true, &password_hash, 1);
    let available = own.computations.total.bytes;
    let required = reservation_bytes(e, k, bound).unwrap();
    assert!(initial < available && available < required, "beyond its own allocation, not only the initial one");
    match fx.convert_offline() {
        Err(HandoffError::Conversion(ConversionError::Unsupported { resource, required: found_required, available: found })) => {
            assert_eq!((resource, found_required, found), (Resource::CredentialComputations, required, available));
        }
        other => panic!("{:?}", other.err()),
    }
    assert_eq!(snapshot(&fx.root), before);
    assert_eq!(fx.standing(), standing, "an outgoing authority awaiting conversion, unchanged");
    eprintln!("LIMITATION-A E={e} K={k} required={required} own_computations={available} initial_computations={initial}");
}
