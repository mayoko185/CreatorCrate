//! The healthy-authority emergency credential reset (NAA-WP7-B2-RESUME-01)
//! over real disposable installations: eligibility of healthy enabled
//! version-1 and version-2 authority and the refusal of every other
//! classification with nothing changed; the reference and its two
//! confirmations; refused, cancelled and failed password entry; the complete
//! transition and everything it preserves; rollback, uncertain commitment
//! reconciled as applied and as not applied, unavailable reconciliation and
//! checked closure failures; the measured working set; and the actual worker
//! executable reading the password through a pseudo-terminal. The WP7-B
//! harness (sites, snapshots, hot journals, pseudo-terminals) is reused.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, Stdio};

use super::*;
use crate::authentication::credentials::{Hasher, Verified, Verifier};
use crate::authentication::evidence::{Origin, Record};
use crate::authentication::layout::{DIRECTORY, EVIDENCE};
use crate::authentication::reconstruction::tests::{
    NEW_PASSWORD, OLD_PASSWORD, OLD_USER, PEPPER, SECRET, STOPPED_STATUS, Site, hot_journal, own, pair, program, read_until, run_job,
    run_worker, site, text, write_master, write_tolerant,
};
use crate::authentication::recovery::export::Disposition;
use crate::authentication::security::{CreationOwner, Security};
use crate::authentication::service::ResolvedSession;
use crate::authentication::service_tests::fault::{self as body_fault, Fault as BodyFault};
use crate::authentication::tests::fault::{self as storage_fault, Fault as StorageFault};
use crate::authentication::{InitialAuthority, ProvisioningAuthority};

/// A provisioned enabled (or disabled) installation with `sessions` stored
/// sessions; with `exported`, a verified recovery export `a` (which makes the
/// lifecycle evidence version 2), otherwise version-1 evidence.
fn provisioned(enabled: bool, exported: bool, sessions: usize) -> (Site, Identity) {
    let site = site();
    let installation = own(&site.root);
    let hash = Hasher::new(text(OLD_PASSWORD)).hash().unwrap();
    let initial = InitialAuthority {
        enabled,
        operator_username: enabled.then(|| OLD_USER.to_owned()),
        password_hash: enabled.then(|| String::from(hash.as_str())),
        session_secret: enabled.then(|| SECRET.to_owned()),
        csrf_pepper: PEPPER.to_owned(),
    };
    let provisioned = installation.provision(ProvisioningAuthority::affirmed(), initial).unwrap();
    assert!(installation.release().is_ok());
    if exported {
        assert_eq!(site.export("a.export", "a.key").publication, Disposition::Verified);
    }
    for index in 0..sessions {
        site.sql(&format!(
            "INSERT INTO sessions VALUES ('{:064x}', '{OLD_USER}', 'csrf-{index}', '2026-12-17T00:00:00.000Z', '2099-01-01T00:00:00.000Z', 1)",
            index + 1
        ));
    }
    // The application's own data, which the reset never touches.
    fs::write(site.root.join("creatorcrate.db"), b"application database bytes").unwrap();
    fs::write(site.projects.join("artwork.png"), b"artwork bytes").unwrap();
    (site, provisioned.installation)
}

fn examined(site: &Site) -> Examination {
    let installation = own(&site.root);
    let examination = super::examine(&installation);
    assert!(installation.release().is_ok(), "settled after {examination:?}");
    examination
}

/// A reset with both confirmations and the entry's two answers; the entry
/// records whether it was asked.
fn reset_with(site: &Site, [acknowledgement, confirmation]: [&str; 2], entered: Result<(&str, &str), terminal::EntryError>) -> (Report, bool) {
    let installation = own(&site.root);
    let program = program();
    let mut asked = false;
    let mut entry = || {
        asked = true;
        entered.clone().map(|(first, second)| (text(first), text(second)))
    };
    let report = super::reset(&installation, Request { acknowledgement, confirmation, entry: &mut entry, program: &program });
    if installation.release().is_err() {
        panic!("not settled after {report:?}");
    }
    (report, asked)
}

fn reset(site: &Site, reference: &str) -> Report {
    reset_with(site, [reference, reference], Ok((NEW_PASSWORD, NEW_PASSWORD))).0
}

/// The stored authority and session count, through the ordinary opening.
fn stored(site: &Site) -> (Authority, i64) {
    let installation = own(&site.root);
    let opened = installation.open().unwrap();
    let authority = opened.opened_authority().clone();
    let sessions = opened.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    opened.close().unwrap();
    assert!(installation.release().is_ok());
    (authority, sessions)
}

fn owner_key(pepper: &str, username: &str) -> crate::authentication::security::CreationOwnerKey {
    let session = ResolvedSession::fixture(username, "a-session-csrf-secret");
    Security::derive_uncovered(pepper).unwrap().creation_owner_key(CreationOwner::Operator(&session)).unwrap()
}

/// A. Healthy enabled version-1 and version-2 authority is eligible: the
/// examination reports the retained username, generation, sessions and a
/// stable reference, and changes nothing.
#[test]
fn healthy_enabled_authority_of_either_version_is_eligible_unchanged() {
    for exported in [false, true] {
        let (site, identity) = provisioned(true, exported, 2);
        let before = site.snapshot();
        let examination = examined(&site);
        assert_eq!(examination.failure, None, "{examination:?}");
        assert_eq!(examination.version, Some(if exported { 2 } else { 1 }));
        assert_eq!(examination.binding.is_some(), exported);
        assert_eq!(examination.installation, Some(identity));
        assert_eq!((examination.generation, examination.sessions), (Some(1), Some(2)));
        assert_eq!(examination.username.as_deref(), Some(OLD_USER));
        assert_eq!(examination.standing.as_deref(), Some("established"));
        let reference = examination.reference.clone().unwrap();
        assert!(well_formed(&reference));
        assert_eq!(site.snapshot(), before, "examination changed nothing");
        assert_eq!(examined(&site).reference, Some(reference.clone()), "a stable reference");
        // The reference is exactly its documented canonical construction.
        let record = site.record();
        let Evidence::Active { store, .. } = record.evidence else { unreachable!() };
        assert_eq!(reference, super::reference(&record, identity, store, 1, OLD_USER));
        // Nothing secret enters the reference's input or the report.
        let text = format!("{examination:?}");
        assert!(!text.contains(PEPPER) && !text.contains(SECRET));
        println!("eligible version {}: reference {}…, username {OLD_USER}, sessions 2", if exported { 2 } else { 1 }, &reference[..12]);
    }
}

/// A. Every other classification is refused under its own class, the
/// examination and a reset alike, with nothing changed and the password never
/// asked for.
#[test]
fn every_ineligible_classification_is_refused_unchanged() {
    type Prepare = fn(&Site);
    let reconstructing: Prepare = |site| {
        let record = site.record();
        let Evidence::Active { installation, store } = record.evidence else { unreachable!() };
        let pending = Evidence::Reconstructing { installation, former: store, store: Identity::parse(&"ab".repeat(16)).unwrap() };
        fs::write(site.root.join(EVIDENCE), Record { evidence: pending, binding: record.binding }.encode()).unwrap();
    };
    let preparing: Prepare = |site| {
        let record = site.record();
        let Evidence::Active { installation, store } = record.evidence else { unreachable!() };
        let preparing = Evidence::Preparing { installation, store, origin: Origin::Provisioning };
        fs::write(site.root.join(EVIDENCE), Record { evidence: preparing, binding: record.binding }.encode()).unwrap();
    };
    let cases: [(&str, bool, Prepare, &str); 16] = [
        ("healthy disabled", false, |_| {}, "authentication-disabled"),
        ("authority lost", true, |site| fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap(), "damaged-authority"),
        ("corrupt database", true, |site| fs::OpenOptions::new().write(true).open(site.database()).unwrap().set_len(50).unwrap(), "damaged-authority"),
        ("inconsistent authority", true, |site| site.sql("DELETE FROM authority"), "damaged-authority"),
        ("mismatched pepper", true, |site| site.sql(&format!("UPDATE authority SET csrf_pepper = '{}'", "bb".repeat(32))), "damaged-authority"),
        ("mismatched store", true, |site| site.sql(&format!("UPDATE authority SET store = '{}'", "ab".repeat(16))), "damaged-authority"),
        ("retired store", true, |site| site.sql("UPDATE authority SET activation = 'retired'"), "damaged-authority"),
        ("foreign store", true, |site| site.sql(&format!("UPDATE authority SET installation = '{}'", "cd".repeat(16))), "not-established"),
        ("interrupted reconstruction", true, reconstructing, "interrupted-reconstruction"),
        ("interrupted preparation", true, preparing, "not-established"),
        ("missing evidence", true, |site| fs::remove_file(site.root.join(EVIDENCE)).unwrap(), "not-established"),
        ("damaged evidence", true, |site| fs::write(site.root.join(EVIDENCE), b"{}\n").unwrap(), "damaged-evidence"),
        ("unsupported schema", true, |site| site.sql("PRAGMA user_version = 2"), "unsupported-schema"),
        ("temporary access failure", true, |site| fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o000)).unwrap(), "unavailable"),
        ("hot journal", true, |site| hot_journal(&site.database()), "unresolved-journal"),
        ("legacy authority awaiting conversion", true, |site| {
            fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap();
            fs::remove_file(site.root.join(EVIDENCE)).unwrap();
            let legacy = site.root.join("auth-enablement.json");
            fs::write(&legacy, format!("{{\n  \"enabled\": true,\n  \"sessionSecret\": \"{SECRET}\",\n  \"csrfPepper\": \"{PEPPER}\",\n  \"updatedAt\": \"2026-12-14T10:00:00.000Z\"\n}}\n")).unwrap();
            fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
        }, "legacy-unconverted"),
    ];
    for (name, enabled, prepare, class) in cases {
        let (site, _) = provisioned(enabled, true, 1);
        prepare(&site);
        let before = site.snapshot();
        let journal_pair = pair(&site.root.join(DIRECTORY));
        let examination = examined(&site);
        let failure = examination.failure.clone().unwrap_or_else(|| panic!("{name}: eligible"));
        assert_eq!(failure.class(), class, "{name}: {failure:?}");
        assert!(examination.reference.is_none(), "{name}");
        let (report, asked) = reset_with(&site, [&"0".repeat(64), &"0".repeat(64)], Ok((NEW_PASSWORD, NEW_PASSWORD)));
        assert_eq!(report.failure.as_ref().map(Failure::class), Some(class), "{name}: {report:?}");
        assert_eq!(report.transition, Transition::None);
        assert!(!asked, "{name}: the password is never asked for");
        assert_eq!(site.snapshot(), before, "{name}: unchanged");
        if name == "hot journal" {
            assert!(site.journal().exists());
            assert_eq!(pair(&site.root.join(DIRECTORY)), journal_pair, "the database and its journal byte for byte");
            assert_eq!(failure, Failure::Unresolved);
        }
        if name == "temporary access failure" {
            fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
        }
        println!("refused {name}: {class}: {failure}; next: {}", failure.next());
    }
}

/// A. Confirmation: a mismatched acknowledgement or confirmation, and a
/// reference made stale by an authority change, refuse before the password
/// is asked for, with nothing changed.
#[test]
fn the_reference_must_be_confirmed_twice_and_current() {
    let (site, _) = provisioned(true, true, 1);
    let reference = examined(&site).reference.unwrap();
    let before = site.snapshot();
    let wrong = "f".repeat(64);
    for supplied in [[wrong.as_str(), reference.as_str()], [reference.as_str(), wrong.as_str()], [wrong.as_str(), wrong.as_str()]] {
        let (report, asked) = reset_with(&site, supplied, Ok((NEW_PASSWORD, NEW_PASSWORD)));
        assert_eq!((report.failure, report.transition, asked), (Some(Failure::Reference), Transition::None, false));
    }
    assert_eq!(site.snapshot(), before);
    // Any authority change advances the generation: the reference is stale.
    site.sql("UPDATE authority SET generation = generation + 1");
    let changed = site.snapshot();
    let (report, asked) = reset_with(&site, [&reference, &reference], Ok((NEW_PASSWORD, NEW_PASSWORD)));
    assert_eq!((report.failure, asked), (Some(Failure::Reference), false));
    assert_eq!(site.snapshot(), changed);
    // A completed reset makes its own reference stale.
    let fresh = examined(&site).reference.unwrap();
    assert_ne!(fresh, reference);
    assert_eq!(reset(&site, &fresh).transition, Transition::Applied);
    let (report, asked) = reset_with(&site, [&fresh, &fresh], Ok((NEW_PASSWORD, NEW_PASSWORD)));
    assert_eq!((report.failure, asked), (Some(Failure::Reference), false), "never replayed with a used reference");
}

/// A, C. Refused and cancelled entry and an exhausted generation change
/// nothing.
#[test]
fn refused_or_cancelled_entry_changes_nothing() {
    let (site, _) = provisioned(true, false, 2);
    let reference = examined(&site).reference.unwrap();
    let before = site.snapshot();
    for (entered, expected) in [
        (Ok((NEW_PASSWORD, "replacement passphrase 3")), "Mismatch"),
        (Ok(("short", "short")), "TooShort"),
        (Ok((" edge whitespace pass", " edge whitespace pass")), "EdgeWhitespace"),
        (Err(terminal::EntryError::Cancelled), "cancelled"),
        (Err(terminal::EntryError::Suspended), "stop request"),
        (Err(terminal::EntryError::NoTerminal(rustix::io::Errno::NXIO)), "no controlling terminal"),
        (Err(terminal::EntryError::Bound), "bound"),
    ] {
        let (report, asked) = reset_with(&site, [&reference, &reference], entered);
        assert!(asked);
        let failure = report.failure.unwrap();
        assert!(format!("{failure} {failure:?}").contains(expected), "{expected}: {failure}");
        assert_eq!(report.transition, Transition::None);
        assert_eq!(site.snapshot(), before, "{expected}: unchanged");
    }
    // An exhausted generation refuses before the password is asked for.
    site.sql(&format!("UPDATE authority SET generation = {}", i64::MAX));
    let exhausted = site.snapshot();
    let reference = examined(&site).reference.unwrap();
    let (report, asked) = reset_with(&site, [&reference, &reference], Ok((NEW_PASSWORD, NEW_PASSWORD)));
    assert_eq!((report.failure, report.transition, asked), (Some(Failure::Exhausted), Transition::None, false));
    assert_eq!(site.snapshot(), exhausted);
}

/// B. The complete transition for version-1 and version-2 authority: the new
/// password verifies and the old one does not, every session is gone, a
/// fresh signing secret, the generation advanced exactly once; enabled mode,
/// username, identities, the exact pepper, the lifecycle evidence, recovery
/// exports, username-derived creation ownership, the application database
/// and artwork are unchanged; no authentication storage is replaced.
#[test]
fn the_reset_replaces_credential_secret_and_sessions_and_preserves_everything_else() {
    for exported in [false, true] {
        let (site, identity) = provisioned(true, exported, 3);
        let (before, sessions) = stored(&site);
        assert_eq!(sessions, 3);
        let evidence = fs::read(site.root.join(EVIDENCE)).unwrap();
        let database_inode = fs::metadata(site.database()).unwrap().ino();
        let owner = owner_key(PEPPER, OLD_USER);
        let reference = examined(&site).reference.unwrap();
        let report = reset(&site, &reference);
        assert_eq!((report.failure.as_ref(), report.transition), (None, Transition::Applied), "{report:?}");
        assert_eq!((report.generation_after, report.sessions_invalidated), (Some(2), Some(3)));
        let (after, sessions) = stored(&site);
        assert_eq!(sessions, 0, "every previous session invalidated");
        assert!(after.enabled, "authentication stays enabled");
        assert_eq!(after.operator_username.as_deref(), Some(OLD_USER), "the username unchanged");
        assert_eq!((after.installation, after.store, after.retired), (before.installation, before.store, false));
        assert_eq!(after.installation, identity);
        assert_eq!(after.csrf_pepper, PEPPER, "the exact original pepper");
        assert_eq!(after.generation, before.generation + 1, "advanced exactly once");
        let secret = after.session_secret.clone().unwrap();
        assert!(secret.len() == 64 && secret != SECRET, "a fresh session-signing secret");
        let hash = after.password_hash.clone().unwrap();
        assert_eq!(Verifier::new(text(NEW_PASSWORD), &hash).verify(), Verified::Match, "new password accepted");
        assert_eq!(Verifier::new(text(OLD_PASSWORD), &hash).verify(), Verified::Mismatch, "previous password refused");
        assert_eq!(fs::read(site.root.join(EVIDENCE)).unwrap(), evidence, "lifecycle evidence byte for byte");
        assert_eq!(fs::metadata(site.database()).unwrap().ino(), database_inode, "the same database, never replaced");
        assert!(!site.journal().exists());
        assert!(owner_key(&after.csrf_pepper, after.operator_username.as_deref().unwrap()) == owner, "creation ownership continues");
        assert_eq!(fs::read(site.root.join("creatorcrate.db")).unwrap(), b"application database bytes");
        assert_eq!(fs::read(site.projects.join("artwork.png")).unwrap(), b"artwork bytes");
        // Ordinary startup admits it; the examination is eligible again with
        // a new reference, generation 2 and no session.
        let again = examined(&site);
        assert_eq!((again.failure, again.generation, again.sessions), (None, Some(2), Some(0)));
        assert_ne!(again.reference, Some(reference));
        if exported {
            // The earlier recovery export verifies the operational pepper.
            let installation = own(&site.root);
            let recovered = reconstruction::examine(&installation, &site.out.join("a.export"), &site.out.join("a.key"));
            assert!(installation.release().is_ok());
            assert!(recovered.verified && recovered.failure == Some(reconstruction::Failure::Healthy), "{recovered:?}");
        }
        println!("reset version {}: generation 1 -> 2, 3 sessions invalidated, fresh secret, pepper and evidence unchanged", if exported { 2 } else { 1 });
    }
}

/// C. A transaction that fails is rolled back, confirmed, with nothing
/// applied; a failure before the transaction changes nothing.
#[test]
fn failures_before_and_inside_the_transaction_apply_nothing() {
    let (site, _) = provisioned(true, true, 2);
    let reference = examined(&site).reference.unwrap();
    let before = stored(&site);
    let snapshot = site.snapshot();
    stop::arm(stop::Stop::BeforeTransaction);
    let report = reset(&site, &reference);
    assert_eq!((report.failure, report.transition), (Some(Failure::Stopped(stop::Stop::BeforeTransaction)), Transition::None));
    assert_eq!(site.snapshot(), snapshot, "nothing before the authoritative mutation");
    body_fault::arm(BodyFault::BodyFails);
    let report = reset(&site, &reference);
    assert!(matches!(report.failure, Some(Failure::RolledBack(AuthError::Simulated))), "{report:?}");
    assert_eq!(report.transition, Transition::RolledBack);
    assert_eq!(stored(&site), before, "rolled back completely");
    assert!(!site.journal().exists());
    // Nothing was spent: the same reference still resets.
    assert_eq!(reset(&site, &reference).transition, Transition::Applied);
}

/// C. Uncertain commitment, reconciled by checked reopening: a commit that
/// applied is observed applied (the generation advanced once, never twice);
/// an unconfirmed rollback that did not apply is observed not applied; an
/// unavailable reopening leaves the outcome unresolved and nothing is
/// replayed.
#[test]
fn uncertain_commitment_is_reconciled_never_replayed() {
    // Applied.
    let (site, _) = provisioned(true, true, 2);
    let reference = examined(&site).reference.unwrap();
    storage_fault::arm(StorageFault::CommitUnconfirmed);
    let report = reset(&site, &reference);
    assert_eq!((report.failure.as_ref(), report.transition), (None, Transition::Applied), "{report:?}");
    let (after, sessions) = stored(&site);
    assert_eq!((after.generation, sessions), (2, 0), "applied once");
    assert_eq!(Verifier::new(text(NEW_PASSWORD), after.password_hash.as_deref().unwrap()).verify(), Verified::Match);

    // Not applied: the body fails and its rollback is not confirmed.
    let (site, _) = provisioned(true, true, 2);
    let reference = examined(&site).reference.unwrap();
    let before = stored(&site);
    body_fault::arm(BodyFault::BodyFails);
    storage_fault::arm(StorageFault::RollbackFails);
    let report = reset(&site, &reference);
    assert_eq!(report.transition, Transition::NotApplied, "{report:?}");
    assert_eq!(report.failure, Some(Failure::NotApplied));
    assert_eq!(stored(&site), before, "nothing applied");

    // Unresolved: the reopening is unavailable after an applied commit.
    let (site, _) = provisioned(true, true, 2);
    let reference = examined(&site).reference.unwrap();
    storage_fault::arm(StorageFault::CommitUnconfirmed);
    stop::arm(stop::Stop::Reopening);
    let report = reset(&site, &reference);
    assert_eq!((report.failure, report.transition), (Some(Failure::Uncertain), Transition::Unresolved));
    let (after, _) = stored(&site);
    assert_eq!(after.generation, 2, "the actual outcome: applied once, never repeated");
    let (report, asked) = reset_with(&site, [&reference, &reference], Ok((NEW_PASSWORD, NEW_PASSWORD)));
    assert_eq!((report.failure, asked), (Some(Failure::Reference), false), "never blindly repeated");
    let again = examined(&site);
    assert_eq!(again.generation, Some(2), "a new examination establishes the generation");
    println!("uncertain commitment: applied once; not applied; unresolved reported without replay");
}

/// C. Checked closure failures: the examination's refused closure leaves the
/// connection in custody, refuses and is settled before release; a closure
/// that fails after an applied transaction is settled before the reopening
/// verifies it.
#[test]
fn checked_closure_failures_are_settled_or_reported() {
    let (site, _) = provisioned(true, true, 1);
    let before = site.snapshot();
    let installation = own(&site.root);
    storage_fault::arm(StorageFault::CloseFails);
    let examination = super::examine(&installation);
    assert_eq!(examination.failure.as_ref().map(Failure::class), Some("unavailable"), "{examination:?}");
    assert!(installation.release().is_ok(), "the connection in custody is settled before release");
    assert_eq!(site.snapshot(), before);

    let reference = examined(&site).reference.unwrap();
    // Closures before the transaction's own: the size-learning opening and
    // the examination's connection.
    storage_fault::arm_after(StorageFault::CloseFails, 2);
    let report = reset(&site, &reference);
    assert_eq!((report.failure.as_ref(), report.transition), (None, Transition::Applied), "{report:?}");
    assert!(!storage_fault::armed(), "the closure failure was exercised");
    assert_eq!(stored(&site).0.generation, 2);
}

/// Conflicting ownership: while another owner holds the installation, no
/// examination or reset can own it.
#[test]
fn conflicting_ownership_refuses() {
    let (site, _) = provisioned(true, true, 0);
    let held = own(&site.root);
    assert!(matches!(Installation::establish(&site.root, &[]), Err(AuthError::Ownership(_))));
    assert!(held.release().is_ok());
    assert!(examined(&site).failure.is_none());
}

/// AP-01, RS-01: the measured Rust heap of an examination and of a whole
/// reset (ordinary and body-maximal passwords) stays within its reservation
/// in the installation's approved allocation (SQLite and the computation
/// child allocate outside the counting allocator: their allowances are
/// reserved beside).
#[test]
fn the_reset_working_set_stays_within_its_reservation() {
    let maximal: Vec<u16> = "m".repeat(allocation::BODY_UNITS).encode_utf16().collect();
    let ordinary: Vec<u16> = NEW_PASSWORD.encode_utf16().collect();
    for units in [&ordinary, &maximal] {
        let (site, _) = provisioned(true, true, 4);
        let installation = own(&site.root);
        let mut report = Examination::default();
        let facts = super::assess(&installation, &mut report).unwrap();
        let (examination, examined_peak) = crate::allocations::measure_charged(|| super::examine(&installation));
        assert!(examination.failure.is_none());
        let a = facts.sizes.authority_bytes();
        let examination_reserved = CONNECTION_BYTES + standing_bytes(a) + REFERENCE_BYTES + authority_copy(a);
        assert!(examined_peak <= examination_reserved, "examination measured {examined_peak} > reserved {examination_reserved}");
        let reference = examination.reference.unwrap();
        let program = program();
        let mut entry = || Ok((CredentialText::collect_exact(units.iter().copied()), CredentialText::collect_exact(units.iter().copied())));
        let request = Request { acknowledgement: &reference, confirmation: &reference, entry: &mut entry, program: &program };
        let (report, peak) = crate::allocations::measure_charged(|| super::reset(&installation, request));
        assert!(installation.release().is_ok());
        assert_eq!(report.transition, Transition::Applied, "{report:?}");
        let grown = Sizes { authority: facts.sizes.authority + (encoded_len() + 2 * SECRET_BYTES) as u64, ..facts.sizes }.authority_bytes();
        let reserved = reserved_bytes(grown);
        assert!(peak <= reserved, "reset measured {peak} > reserved {reserved}");
        let allocation = Allocation::calculate(InstallationFacts { sizes: Sizes { authority: grown, ..facts.sizes }, installed: 0 }, 1).unwrap();
        assert!(reserved <= allocation.authentication.total.bytes, "within the installation's approved Authentication capacity");
        println!(
            "WP7B2-RESET-BYTES (password {} units): examination measured {examined_peak}, reserved {examination_reserved}; reset measured {peak}, reserved {reserved} (connection {CONNECTION_BYTES}, standing {}, entry {}, state {}); authority {a} -> {grown} bytes; allocation authentication {} computations {}",
            units.len(),
            standing_bytes(grown),
            reconstruction::ENTRY_BYTES,
            state_bytes(grown),
            allocation.authentication.total.bytes,
            allocation.computations.total.bytes,
        );
    }
}

/// D. The actual worker executable: examination and reset as separate
/// processes, the password and its confirmation read through a real
/// pseudo-terminal with echo off and never echoed or reported; a mismatch, a
/// stop request (^Z, under job control) and an interrupt refuse with nothing
/// changed and the terminal restored; then a successful reset; without a
/// controlling terminal the reset refuses before anything changes.
#[test]
fn the_worker_resets_through_its_terminal_without_echo() {
    let (site, _) = provisioned(true, true, 2);
    let root = site.root.to_string_lossy().into_owned();
    let worker = crate::authentication::reconstruction::tests::worker();
    // Beside, never above, the installation root: the worker refuses a
    // temporary directory that reaches its reserved storage.
    let tmp = site.out.parent().unwrap().join("tmp");
    let _ = fs::create_dir(&tmp);
    let environment = |command: &mut Command| {
        command
            .env_clear()
            .env("APP_DATA_ROOT", &site.root)
            .env("DATABASE_PATH", site.root.join("creatorcrate.db"))
            .env("PROJECTS_ROOT", &site.projects)
            .env("TMPDIR", &tmp);
    };
    let examine = || {
        let mut command = Command::new(&worker);
        environment(&mut command);
        let output = command.args(["--examine-authentication-reset", root.as_str()]).stdin(Stdio::null()).output().unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    };
    let (code, stdout) = examine();
    assert_eq!(code, Some(0), "{stdout}");
    for field in ["\"outcome\":\"eligible\"", "\"operator_username\":\"operator.one\"", "\"sessions\":2", "\"generation\":1", "\"changed\":\"nothing\"", "\"database\":\"closed\"", "\"ownership\":\"released\"", "every existing authenticated session is invalidated"] {
        assert!(stdout.contains(field), "{field}: {stdout}");
    }
    let reference = stdout.split("\"reference\":\"").nth(1).unwrap()[..64].to_owned();
    let args = ["--reset-authentication-credentials", root.as_str(), "--acknowledge-session-invalidation", reference.as_str(), "--confirm-credential-reset", reference.as_str()];
    let before = site.snapshot();
    let echo = libc::ECHO | libc::ICANON;

    // Mismatched confirmation.
    let (status, stdout, stderr, seen, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_master(master, b"something else entirely\r");
    });
    assert_eq!(status.code(), Some(1), "{stdout} {stderr}");
    assert!(stdout.contains("\"outcome\":\"refused\"") && stdout.contains("\"refusal\":\"invalid-password\"") && stdout.contains("Mismatch"), "{stdout}");
    assert!(!seen.contains(NEW_PASSWORD) && !stdout.contains(NEW_PASSWORD) && !stderr.contains(NEW_PASSWORD), "never echoed or reported");
    assert_eq!(flags & echo, echo, "terminal restored");
    assert_eq!(site.snapshot(), before);

    // A stop request under job control cancels the entry.
    let (status, stdout, stderr, _, flags) = run_job(&site, &args, |master, seen| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"partial secret\x1a");
    });
    assert_ne!(status.code(), Some(STOPPED_STATUS), "stopped by ^Z: {stdout} {stderr}");
    assert_eq!(status.code(), Some(1), "{stdout} {stderr}");
    assert!(stdout.contains("\"refusal\":\"entry-cancelled\"") && stdout.contains("stop request") && !stdout.contains("partial secret"), "{stdout}");
    assert_eq!(flags & echo, echo);
    assert_eq!(site.snapshot(), before);

    // An interrupt.
    let (status, _, _, _, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"partial\x03");
    });
    assert_eq!((status.signal(), flags & echo), (Some(libc::SIGINT), echo), "terminal restored by the signal handler");
    assert_eq!(site.snapshot(), before);

    // Without a controlling terminal.
    let mut command = Command::new(&worker);
    environment(&mut command);
    // SAFETY: only setsid between fork and exec: a new session without a
    // controlling terminal.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let output = command.args(args).stdin(Stdio::null()).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("\"refusal\":\"no-terminal\"") && stdout.contains("no controlling terminal"), "{stdout}");
    assert_eq!(site.snapshot(), before);

    // Erase handling and success.
    let (status, stdout, stderr, seen, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, format!("{NEW_PASSWORD}xx\x7f\x7f\r").as_bytes());
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
    });
    assert_eq!(status.code(), Some(0), "{stdout} {stderr}");
    for field in ["\"outcome\":\"reset\"", "\"transition\":\"applied\"", "\"generation_after\":2", "\"sessions_invalidated\":2", "\"authentication\":\"enabled\"", "\"operator_username\":\"operator.one\"", "\"database\":\"closed\"", "\"ownership\":\"released\"", "restart the deployment explicitly"] {
        assert!(stdout.contains(field), "{field}: {stdout}");
    }
    for secret in [NEW_PASSWORD, PEPPER, SECRET] {
        assert!(!seen.contains(secret) && !stdout.contains(secret) && !stderr.contains(secret));
    }
    assert_eq!(flags & echo, echo);
    let (after, sessions) = stored(&site);
    assert_eq!((after.generation, sessions, after.enabled), (2, 0, true));
    assert_eq!(Verifier::new(text(NEW_PASSWORD), after.password_hash.as_deref().unwrap()).verify(), Verified::Match);
    assert!(!after.session_secret.as_deref().is_some_and(|secret| stdout.contains(secret)));

    // The used reference is stale; a new examination reports generation 2.
    let (status, stdout, _, _, _) = run_worker(&site, &args, |_, _, _| {});
    assert_eq!(status.code(), Some(1));
    assert!(stdout.contains("\"refusal\":\"stale-reference\""), "{stdout}");
    let (code, stdout) = examine();
    assert!(code == Some(0) && stdout.contains("\"generation\":2") && stdout.contains("\"sessions\":0"), "{stdout}");

    // The bound: one byte beyond the supported credential input refused.
    let reference = stdout.split("\"reference\":\"").nth(1).unwrap()[..64].to_owned();
    let args = ["--reset-authentication-credentials", root.as_str(), "--acknowledge-session-invalidation", reference.as_str(), "--confirm-credential-reset", reference.as_str()];
    let (status, stdout, _, _, _) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_tolerant(master, "b".repeat(allocation::BODY_UNITS + 1).as_bytes());
    });
    assert_eq!(status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("exceeds the supported credential input bound"), "{stdout}");
    println!("worker reset terminal: mismatch 1, ^Z 1, interrupt SIGINT, no terminal 1, success 0, stale 1, bound 1");
}


/// The documented allocation inputs are the ones the reservation uses.
#[test]
fn the_reservation_terms_are_the_documented_ones() {
    assert_eq!(SECRET_TEXT_BYTES, 2 * (64 + ALLOCATION_OVERHEAD));
    assert_eq!(state_bytes(1_000), 4 * authority_copy(1_000) + REFERENCE_BYTES + SECRET_TEXT_BYTES);
    assert!(REFERENCE_BYTES >= 3 * RECORD_BYTES);
}
